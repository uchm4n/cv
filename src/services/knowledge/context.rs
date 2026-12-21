use std::collections::{HashMap, HashSet};
use std::ops::Range;

use unicode_normalization::char::is_combining_mark;

use crate::models::{Finding, Intent, JobPayload, KnowledgeTopic, Observation, Passage};

use super::{Catalog, Field, key};

fn topic_category(catalog: &Catalog, topic: &KnowledgeTopic) -> String {
    catalog
        .category_name(topic.category_id)
        .map_or_else(|| "Other".to_string(), str::to_string)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum UnitKey {
    Topic(i64),
    Term(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionKind {
    Required,
    Preferred,
    Responsibility,
    Mention,
    Excluded,
}

struct Occurrence {
    key: UnitKey,
    term: String,
    category: String,
    field: Field,
    span: Range<usize>,
    version: Option<String>,
    order: usize,
    sentence: Range<usize>,
    heading: Option<Range<usize>>,
    section: Option<SectionKind>,
    is_heading_line: bool,
    hint_intents: Vec<Intent>,
    local_intent: Intent,
    local_clear: bool,
    final_intent: Intent,
    group: Option<Range<usize>>,
    professional: bool,
    require_review: bool,
    ambiguous: bool,
}

struct LineInfo {
    range: Range<usize>,
    heading: Option<Range<usize>>,
    section: Option<SectionKind>,
    is_heading_line: bool,
}

struct FieldContext<'a> {
    text: &'a str,
    clauses: Vec<Range<usize>>,
    lines: Vec<LineInfo>,
}

struct Word {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Clone, Copy, Default)]
struct Cues {
    preferred: bool,
    required: bool,
    will: bool,
    action: bool,
}

struct Unit {
    members: Vec<usize>,
    span: Range<usize>,
    group: Option<Range<usize>>,
    link_next: bool,
    cues: Cues,
}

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

pub const CATEGORIES: [&str; 7] = [
    "Languages",
    "Frameworks and runtimes",
    "Databases",
    "Infrastructure",
    "Engineering practices",
    "Professional skills",
    "Other",
];

pub(crate) fn default_category(term: &str) -> Option<&'static str> {
    match key(term).as_str() {
        "php" | "typescript" | "ruby" | "swift" | "kotlin" => Some("Languages"),
        "database architecture" => Some("Databases"),
        _ => None,
    }
}

pub fn classify(catalog: &Catalog, job: &JobPayload, hints: &[Observation]) -> Vec<Finding> {
    classify_with(catalog, job, hints, &[])
}

pub fn classify_anchors(catalog: &Catalog, job: &JobPayload, anchors: &[Observation]) -> Vec<Finding> {
    classify_with(catalog, job, &[], anchors)
}

fn classify_with(catalog: &Catalog, job: &JobPayload, hints: &[Observation], anchors: &[Observation]) -> Vec<Finding> {
    let title_text = job.title.as_deref();
    let description_text = job.description.as_deref();
    let title_ctx = title_text.map(|text| FieldContext::new(text, Field::Title));
    let description_ctx = description_text.map(|text| FieldContext::new(text, Field::Description));

    let mut occurrences = Vec::new();
    for mention in catalog.mentions(job) {
        let (Some(text), Some(ctx)) = (
            match mention.field {
                Field::Title => title_text,
                Field::Description => description_text,
            },
            match mention.field {
                Field::Title => title_ctx.as_ref(),
                Field::Description => description_ctx.as_ref(),
            },
        ) else {
            continue;
        };
        let Some(topic) = catalog.topics.get(&mention.topic_id) else {
            continue;
        };
        let surface = &text[mention.span.clone()];
        let sentence = ctx.sentence_at(&mention.span);
        let line = ctx.line_at(mention.span.start);
        let section = line.and_then(|line| line.section);
        if !technical_sense(
            topic.seed_key.as_deref(),
            surface,
            &text[sentence.clone()],
            &(mention.span.start - sentence.start..mention.span.end - sentence.start),
            section,
        ) {
            continue;
        }
        let ambiguous = ambiguous_seed(topic.seed_key.as_deref(), &topic.name, surface);
        occurrences.push(new_occurrence(
            UnitKey::Topic(mention.topic_id),
            topic.name.clone(),
            topic_category(catalog, topic),
            mention.field,
            mention.span,
            mention.version,
            occurrences.len(),
            sentence,
            line,
            section,
            topic.professional,
            topic.require_review,
            ambiguous,
        ));
    }

    for (observation, claimed) in hints
        .iter()
        .map(|observation| (observation, Some(observation.intent)))
        .chain(anchors.iter().map(|observation| (observation, None)))
    {
        let Some((term, category, evidence)) = valid_observation(observation) else {
            continue;
        };
        let term_atoms = atoms(term);
        let evidence_atoms = atoms(evidence);
        if term_atoms.is_empty() || evidence_atoms.is_empty() {
            continue;
        }

        if let Some(topic) = catalog.lookup(term) {
            let unit_key = UnitKey::Topic(topic.id);
            for (field, text_opt) in [(Field::Title, title_text), (Field::Description, description_text)] {
                let Some(text) = text_opt else {
                    continue;
                };
                let field_atoms = atoms(text);
                let term_positions = find_atoms(&field_atoms, &term_atoms);
                let evidence_positions = find_atoms(&field_atoms, &evidence_atoms);
                for evidence_pos in evidence_positions {
                    let evidence_span =
                        field_atoms[evidence_pos].start..field_atoms[evidence_pos + evidence_atoms.len() - 1].end;
                    for &term_pos in &term_positions {
                        let span = field_atoms[term_pos].start..field_atoms[term_pos + term_atoms.len() - 1].end;
                        if span.start < evidence_span.start || span.end > evidence_span.end {
                            continue;
                        }
                        let Some(existing) = occurrences.iter_mut().find(|occurrence| {
                            occurrence.field == field && occurrence.key == unit_key && occurrence.span == span
                        }) else {
                            continue;
                        };
                        if let Some(intent) = claimed {
                            existing.hint_intents.push(intent);
                        }
                    }
                }
            }
            continue;
        }
        if catalog.aliases.contains_key(&key(term)) {
            continue;
        }

        let display_category = default_category(term).map_or_else(|| canonical_category(category), String::from);
        let (unit_key, display_term, display_category, professional) = (
            UnitKey::Term(key(term)),
            term.to_string(),
            display_category.clone(),
            // A term with no stored subject keeps the observation's
            // category string as its only professional cue.
            display_category == "Professional skills",
        );

        for (field, text_opt, ctx_opt) in [
            (Field::Title, title_text, title_ctx.as_ref()),
            (Field::Description, description_text, description_ctx.as_ref()),
        ] {
            let (Some(text), Some(ctx)) = (text_opt, ctx_opt) else {
                continue;
            };
            let field_atoms = atoms(text);
            let term_positions = find_atoms(&field_atoms, &term_atoms);
            let evidence_positions = find_atoms(&field_atoms, &evidence_atoms);
            let mut seen_spans: Vec<Range<usize>> = Vec::new();
            for evidence_pos in evidence_positions {
                let evidence_span =
                    field_atoms[evidence_pos].start..field_atoms[evidence_pos + evidence_atoms.len() - 1].end;
                for &term_pos in &term_positions {
                    let span = field_atoms[term_pos].start..field_atoms[term_pos + term_atoms.len() - 1].end;
                    if span.start < evidence_span.start || span.end > evidence_span.end {
                        continue;
                    }
                    if seen_spans.contains(&span) {
                        continue;
                    }
                    seen_spans.push(span.clone());

                    if let Some(existing) = occurrences
                        .iter_mut()
                        .find(|occurrence| occurrence.field == field && overlaps(&occurrence.span, &span))
                    {
                        if existing.key == unit_key
                            && let Some(intent) = claimed
                        {
                            existing.hint_intents.push(intent);
                        }
                        continue;
                    }

                    let surface = &text[span.clone()];
                    let sentence = ctx.sentence_at(&span);
                    let line = ctx.line_at(span.start);
                    let section = line.and_then(|line| line.section);
                    let ambiguous = ambiguous_seed(None, term, surface);
                    let mut occurrence = new_occurrence(
                        unit_key.clone(),
                        display_term.clone(),
                        display_category.clone(),
                        field,
                        span,
                        None,
                        occurrences.len(),
                        sentence,
                        line,
                        section,
                        professional,
                        false,
                        ambiguous,
                    );
                    if let Some(intent) = claimed {
                        occurrence.hint_intents.push(intent);
                    }
                    occurrences.push(occurrence);
                }
            }
        }
    }

    for occurrence in &mut occurrences {
        if occurrence.field == Field::Title {
            occurrence.local_intent = Intent::Mention;
            occurrence.local_clear = true;
            occurrence.group = None;
        }
    }

    let mut description_indices: Vec<usize> = occurrences
        .iter()
        .enumerate()
        .filter_map(|(index, occurrence)| (occurrence.field == Field::Description).then_some(index))
        .collect();
    description_indices.sort_by_key(|&index| {
        let occurrence = &occurrences[index];
        (
            occurrence.sentence.start,
            occurrence.sentence.end,
            occurrence.span.start,
            occurrence.span.end,
            occurrence.order,
            index,
        )
    });
    if let Some(description) = description_text {
        let mut start = 0;
        while start < description_indices.len() {
            let sentence = occurrences[description_indices[start]].sentence.clone();
            let mut end = start + 1;
            while end < description_indices.len() && occurrences[description_indices[end]].sentence == sentence {
                end += 1;
            }
            classify_sentence(&description_indices[start..end], description, &mut occurrences);
            start = end;
        }
    }

    for occurrence in &mut occurrences {
        let mut unique: Vec<Intent> = Vec::new();
        for &intent in &occurrence.hint_intents {
            if !unique.contains(&intent) {
                unique.push(intent);
            }
        }
        occurrence.final_intent = match unique.as_slice() {
            [] => occurrence.local_intent,
            [hint] => {
                if *hint == occurrence.local_intent {
                    *hint
                } else if occurrence.local_clear
                    && matches!(occurrence.local_intent, Intent::Excluded | Intent::Mention)
                {
                    occurrence.local_intent
                } else if occurrence.local_clear {
                    Intent::Review
                } else {
                    *hint
                }
            }
            _ => Intent::Review,
        };
    }

    for occurrence in &mut occurrences {
        if occurrence.require_review
            && occurrence.field == Field::Description
            && matches!(
                occurrence.final_intent,
                Intent::Required | Intent::Alternative | Intent::Preferred | Intent::Responsibility
            )
        {
            occurrence.final_intent = Intent::Review;
        }
    }

    let mut ordered: Vec<usize> = (0..occurrences.len()).collect();
    ordered.sort_by_key(|&index| {
        let occurrence = &occurrences[index];
        (
            field_order(occurrence.field),
            occurrence.sentence.start,
            occurrence.span.start,
            occurrence.span.end,
            occurrence.order,
            index,
        )
    });

    let mut entries: Vec<Entry> = Vec::new();
    let mut entry_by_key: HashMap<UnitKey, usize> = HashMap::new();
    for index in ordered {
        let occurrence = &occurrences[index];
        let field_text = match occurrence.field {
            Field::Title => title_text.unwrap_or_default(),
            Field::Description => description_text.unwrap_or_default(),
        };
        let passage = Passage {
            field: occurrence.field,
            excerpt: field_text[occurrence.sentence.clone()].to_string(),
            span: occurrence.sentence.clone(),
            intent: occurrence.final_intent,
            heading: occurrence.heading.clone(),
            version: occurrence.version.clone(),
            group: if occurrence.final_intent == Intent::Alternative {
                occurrence.group.clone()
            } else {
                None
            },
        };
        let entry_index = *entry_by_key.entry(occurrence.key.clone()).or_insert_with(|| {
            entries.push(Entry {
                term: occurrence.term.clone(),
                category: occurrence.category.clone(),
                passages: Vec::new(),
            });
            entries.len() - 1
        });
        let passages = &mut entries[entry_index].passages;
        push_passage(passages, passage);
    }

    entries
        .into_iter()
        .map(|entry| {
            let intent = aggregate_intent(&entry.passages);
            let passages = select_passages(entry.passages, intent);
            Finding {
                term: entry.term,
                category: entry.category,
                intent,
                passages,
            }
        })
        .collect()
}

struct Entry {
    term: String,
    category: String,
    passages: Vec<Passage>,
}

fn field_order(field: Field) -> u8 {
    match field {
        Field::Title => 0,
        Field::Description => 1,
    }
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

#[allow(clippy::too_many_arguments)]
fn new_occurrence(
    key: UnitKey,
    term: String,
    category: String,
    field: Field,
    span: Range<usize>,
    version: Option<String>,
    order: usize,
    sentence: Range<usize>,
    line: Option<&LineInfo>,
    section: Option<SectionKind>,
    professional: bool,
    require_review: bool,
    ambiguous: bool,
) -> Occurrence {
    Occurrence {
        key,
        term,
        category,
        field,
        span,
        version,
        order,
        sentence,
        heading: line.and_then(|line| line.heading.clone()),
        section,
        is_heading_line: line.is_some_and(|line| line.is_heading_line),
        hint_intents: Vec::new(),
        local_intent: Intent::Mention,
        local_clear: false,
        final_intent: Intent::Mention,
        group: None,
        professional,
        require_review,
        ambiguous,
    }
}

fn valid_observation(observation: &Observation) -> Option<(&str, &str, &str)> {
    let term = observation.term.trim();
    let category = observation.category.trim();
    let evidence = observation.evidence.trim();
    if term.is_empty() || evidence.is_empty() {
        return None;
    }
    if term.chars().count() > 96 || category.chars().count() > 64 || evidence.chars().count() > 320 {
        return None;
    }
    Some((term, category, evidence))
}

pub(super) fn canonical_category(category: &str) -> String {
    let normalized = key(category);
    if normalized.is_empty() {
        return "Other".to_string();
    }
    CATEGORIES
        .iter()
        .find(|candidate| key(candidate) == normalized)
        .map_or_else(|| "Other".to_string(), |candidate| (*candidate).to_string())
}

fn classify_sentence(indices: &[usize], text: &str, occurrences: &mut [Occurrence]) {
    let sentence = occurrences[indices[0]].sentence.clone();
    let sentence_text = &text[sentence.clone()];

    let mut sorted = indices.to_vec();
    sorted.sort_by_key(|&index| {
        let occurrence = &occurrences[index];
        (occurrence.span.start, occurrence.span.end, occurrence.order)
    });
    let mut previous_end = 0;
    sorted.retain(|&index| {
        let span = &occurrences[index].span;
        if span.start < previous_end {
            return false;
        }
        previous_end = span.end;
        true
    });

    let mut units: Vec<Unit> = Vec::new();
    let mut run_start = 0;
    while run_start < sorted.len() {
        let mut run_end = run_start;
        let mut run_has_or = false;
        while run_end + 1 < sorted.len() {
            let left = &occurrences[sorted[run_end]];
            let right = &occurrences[sorted[run_end + 1]];
            match classify_gap(gap_after(text, left, right.span.start)) {
                Gap::Or => {
                    run_has_or = true;
                    run_end += 1;
                }
                Gap::List if !run_has_or => run_end += 1,
                Gap::List | Gap::And | Gap::Other => break,
            }
        }
        let members: Vec<usize> = sorted[run_start..=run_end].to_vec();
        if run_has_or {
            let distinct: HashSet<UnitKey> = members.iter().map(|&index| occurrences[index].key.clone()).collect();
            let start = occurrences[members[0]].span.start;
            let end = occurrences[*members.last().expect("non-empty run")].span.end;
            let group = (distinct.len() > 1).then_some(start..end);
            units.push(new_unit(&members, group, occurrences));
        } else {
            for &index in &members {
                units.push(new_unit(&[index], None, occurrences));
            }
        }
        run_start = run_end + 1;
    }

    for index in 0..units.len().saturating_sub(1) {
        let left = &occurrences[*units[index].members.last().expect("non-empty unit")];
        let gap = gap_after(text, left, units[index + 1].span.start);
        let tokens: Vec<String> = words(gap).into_iter().map(|word| word.text).collect();
        units[index].link_next = tokens.is_empty() || tokens == ["and"];
    }

    let sentence_words = words(sentence_text);
    let unit_rel_spans: Vec<Range<usize>> = units.iter().map(|unit| relative(&unit.span, sentence.start)).collect();
    let unit_segments: Vec<(usize, usize)> = unit_rel_spans
        .iter()
        .map(|span| segment_bounds(sentence_text, span, &sentence_words))
        .collect();
    assign_cues(
        &mut units,
        &unit_rel_spans,
        &unit_segments,
        sentence_text,
        &sentence_words,
        phrase_ranges(&sentence_words, PREFERRED_PHRASES),
        |unit| unit.cues.preferred = true,
    );
    assign_cues(
        &mut units,
        &unit_rel_spans,
        &unit_segments,
        sentence_text,
        &sentence_words,
        phrase_ranges(&sentence_words, REQUIRED_PHRASES),
        |unit| unit.cues.required = true,
    );
    assign_cues(
        &mut units,
        &unit_rel_spans,
        &unit_segments,
        sentence_text,
        &sentence_words,
        phrase_ranges(&sentence_words, &[&["will"]]),
        |unit| unit.cues.will = true,
    );
    let actions: Vec<Range<usize>> = sentence_words
        .iter()
        .filter(|word| ACTION_VERBS.contains(&word.text.as_str()))
        .map(|word| word.start..word.end)
        .collect();
    assign_cues(
        &mut units,
        &unit_rel_spans,
        &unit_segments,
        sentence_text,
        &sentence_words,
        actions,
        |unit| unit.cues.action = true,
    );

    propagate_cues(&mut units);

    let mut outcomes: Vec<(Intent, bool, Option<Range<usize>>)> = Vec::with_capacity(units.len());
    for (unit_index, unit) in units.iter().enumerate() {
        let first = unit.members[0];
        let professional = occurrences[first].professional;
        let ambiguous = occurrences[first].ambiguous;
        let section = occurrences[first].section;
        let is_heading_line = unit.members.iter().any(|&index| occurrences[index].is_heading_line);
        let unit_rel = &unit_rel_spans[unit_index];
        let (segment_start, segment_end) = unit_segments[unit_index];
        let segment_words: Vec<Word> = sentence_words
            .iter()
            .filter(|word| word.start >= segment_start && word.end <= segment_end)
            .map(|word| Word {
                start: word.start - segment_start,
                end: word.end - segment_start,
                text: word.text.clone(),
            })
            .collect();
        let unit_segment = (unit_rel.start - segment_start)..(unit_rel.end - segment_start);
        let historical = historical_cue(&segment_words, &unit_segment);
        let exclusion = negation_cue(&segment_words, &unit_segment);
        let benefit_receipt = section == Some(SectionKind::Mention) && receives_benefit(&segment_words, &unit_segment);
        let will = unit.cues.will && !benefit_receipt;
        let action = unit.cues.action && !benefit_receipt;
        let alternative = unit.group.is_some();
        let requirement_context = unit.cues.required || section == Some(SectionKind::Required);

        let (intent, clear) = if historical {
            (Intent::Excluded, true)
        } else if unit.cues.preferred {
            (Intent::Preferred, true)
        } else if exclusion {
            (Intent::Excluded, true)
        } else if alternative && requirement_context {
            (Intent::Alternative, true)
        } else if unit.cues.required {
            (Intent::Required, true)
        } else if section == Some(SectionKind::Excluded) {
            (Intent::Excluded, true)
        } else if will || (section == Some(SectionKind::Mention) && action) {
            (Intent::Responsibility, true)
        } else if let Some(kind) = section {
            (section_intent(kind), true)
        } else if action {
            (Intent::Responsibility, true)
        } else if is_heading_line {
            (Intent::Mention, true)
        } else if professional {
            (Intent::Responsibility, false)
        } else if ambiguous {
            (Intent::Review, false)
        } else {
            (Intent::Mention, false)
        };
        outcomes.push((intent, clear, unit.group.clone()));
    }

    for (unit_index, unit) in units.iter().enumerate() {
        let (intent, clear, group) = &outcomes[unit_index];
        for &member in &unit.members {
            occurrences[member].local_intent = *intent;
            occurrences[member].local_clear = *clear;
            occurrences[member].group = group.clone();
        }
    }
}

fn new_unit(members: &[usize], group: Option<Range<usize>>, occurrences: &[Occurrence]) -> Unit {
    let start = members
        .iter()
        .map(|&index| occurrences[index].span.start)
        .min()
        .unwrap_or(0);
    let end = members
        .iter()
        .map(|&index| occurrences[index].span.end)
        .max()
        .unwrap_or(0);
    Unit {
        members: members.to_vec(),
        span: start..end,
        group,
        link_next: false,
        cues: Cues::default(),
    }
}

enum Gap {
    Or,
    List,
    And,
    Other,
}

fn gap_after<'a>(text: &'a str, left: &Occurrence, right_start: usize) -> &'a str {
    let gap = &text[left.span.end..right_start];
    let Some(version) = left.version.as_deref() else {
        return gap;
    };
    let Some(rest) = gap.trim_start().strip_prefix(version) else {
        return gap;
    };
    let boundary = rest.chars().next().is_none_or(|ch| !ch.is_ascii_digit() && ch != '.');
    if boundary { rest } else { gap }
}

fn classify_gap(gap: &str) -> Gap {
    let tokens: Vec<String> = words(gap).into_iter().map(|word| word.text).collect();
    if tokens.is_empty() {
        if gap.contains('/') { Gap::Or } else { Gap::List }
    } else if tokens == ["or"] {
        Gap::Or
    } else if tokens == ["and"] {
        Gap::And
    } else {
        Gap::Other
    }
}

fn relative(range: &Range<usize>, offset: usize) -> Range<usize> {
    range.start - offset..range.end - offset
}

fn assign_cues(
    units: &mut [Unit],
    unit_spans: &[Range<usize>],
    segments: &[(usize, usize)],
    sentence: &str,
    words: &[Word],
    cues: Vec<Range<usize>>,
    mut mark: impl FnMut(&mut Unit),
) {
    for cue in cues {
        let (start, end) = segment_bounds(sentence, &cue, words);
        if negated_cue(words, start..end, &cue) {
            continue;
        }
        let mut candidates: Vec<usize> = segments
            .iter()
            .enumerate()
            .filter(|(_, (start, end))| *start <= cue.start && cue.end <= *end)
            .map(|(index, _)| index)
            .collect();
        if candidates.is_empty() {
            if !orphan_cue_can_attach(words, start, end) {
                continue;
            }
            candidates.extend(0..units.len());
        }
        let Some(index) = candidates
            .into_iter()
            .min_by_key(|&index| (cue_distance(&unit_spans[index], &cue), index))
        else {
            continue;
        };
        mark(&mut units[index]);
    }
}

fn negated_cue(words: &[Word], segment: Range<usize>, cue: &Range<usize>) -> bool {
    let preceding: Vec<&str> = words
        .iter()
        .filter(|word| word.start >= segment.start && word.end <= segment.end && word.end <= cue.start)
        .map(|word| word.text.as_str())
        .collect();
    let tail = &preceding[preceding.len().saturating_sub(3)..];
    if contains_sequence(tail, &["not", "only"]) || contains_sequence(tail, &["no", "doubt"]) {
        return false;
    }
    if contains_sequence(tail, &["no", "longer"]) {
        return true;
    }
    if tail
        .iter()
        .any(|word| matches!(*word, "not" | "never" | "no" | "without" | "neither"))
    {
        return true;
    }
    tail.windows(2).any(|pair| {
        matches!(
            pair[0],
            "isn" | "aren" | "don" | "doesn" | "didn" | "won" | "couldn" | "shouldn" | "wouldn" | "can"
        ) && pair[1] == "t"
    })
}

fn orphan_cue_can_attach(words: &[Word], start: usize, end: usize) -> bool {
    let clause: Vec<&str> = words
        .iter()
        .filter(|word| word.start >= start && word.end <= end)
        .map(|word| word.text.as_str())
        .collect();
    let Some(&first) = clause.first() else {
        return false;
    };
    // "but a plus" continues the previous subject; "and a degree is a plus" does not.
    if PREFERRED_PHRASES
        .iter()
        .any(|phrase| contains_sequence(&clause, phrase))
    {
        return is_preference_ellipsis(&clause);
    }
    !matches!(
        first,
        "a" | "an"
            | "the"
            | "this"
            | "that"
            | "these"
            | "those"
            | "our"
            | "your"
            | "their"
            | "its"
            | "his"
            | "her"
            | "we"
            | "you"
            | "they"
            | "i"
            | "it"
            | "some"
            | "any"
            | "every"
            | "each"
            | "no"
            | "free"
            | "access"
            | "company"
            | "team"
            | "degree"
            | "benefits"
    )
}

fn is_preference_ellipsis(clause: &[&str]) -> bool {
    let mut has_cue = false;
    for &word in clause {
        let filler = matches!(
            word,
            "a" | "an"
                | "the"
                | "is"
                | "are"
                | "be"
                | "being"
                | "been"
                | "was"
                | "were"
                | "would"
                | "will"
                | "can"
                | "could"
                | "should"
                | "may"
                | "might"
                | "also"
                | "just"
                | "only"
                | "still"
                | "too"
                | "very"
                | "really"
                | "definitely"
                | "certainly"
                | "truly"
                | "always"
                | "usually"
                | "often"
                | "big"
                | "huge"
                | "real"
                | "strong"
                | "definite"
                | "genuine"
                | "valuable"
                | "major"
                | "to"
                | "have"
        );
        let cue = PREFERRED_PHRASES.iter().any(|phrase| phrase.contains(&word));
        if cue && !matches!(word, "a" | "an" | "to" | "have" | "would" | "be") {
            has_cue = true;
        }
        if !filler && !cue {
            return false;
        }
    }
    has_cue
}

fn receives_benefit(words: &[Word], unit: &Range<usize>) -> bool {
    let texts: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    let prefix = texts
        .iter()
        .take_while(|&&word| {
            matches!(
                word,
                "a" | "an" | "the" | "free" | "unlimited" | "complimentary" | "full"
            )
        })
        .count();
    if words.get(prefix).is_some_and(|word| word.start == unit.start)
        && matches!(texts[..prefix].last(), Some(&"free" | &"complimentary" | &"unlimited"))
    {
        return true;
    }
    texts.iter().enumerate().any(|(index, &word)| match word {
        "receive" | "receives" | "received" | "receiving" | "enjoy" | "enjoys" | "enjoyed" | "enjoying" | "gain"
        | "gains" | "gained" | "gaining" => recipient_governed(&texts, index) || index == prefix,
        "get" | "gets" | "getting" => {
            (recipient_governed(&texts, index) || index == 0) && texts.get(index + 1) != Some(&"to")
        }
        "access" => texts.get(index + 1) == Some(&"to") && (recipient_governed(&texts, index) || index == prefix),
        "offer" | "offers" | "offering" | "offered" | "provide" | "provides" | "providing" | "provided" | "fund"
        | "funds" | "funded" | "funding" | "reimburse" | "reimburses" | "reimbursed" => {
            passive_or_provider(&texts, index) || preceded_by_unit(words, index, unit)
        }
        "allowance" | "allowances" | "stipend" | "stipends" | "reimbursement" | "reimbursements" => {
            receipt_noun(&texts, index)
        }
        _ => false,
    })
}

fn preceded_by_unit(words: &[Word], index: usize, unit: &Range<usize>) -> bool {
    index > 0 && {
        let previous = &words[index - 1];
        previous.start >= unit.start && previous.end <= unit.end
    }
}

fn recipient_governed(texts: &[&str], index: usize) -> bool {
    let mut at = index;
    let mut looked = 0;
    while at > 0 && looked < 5 {
        at -= 1;
        looked += 1;
        let word = texts[at];
        if matches!(
            word,
            "will"
                | "would"
                | "can"
                | "could"
                | "may"
                | "might"
                | "should"
                | "have"
                | "has"
                | "had"
                | "is"
                | "are"
                | "be"
                | "being"
                | "been"
                | "was"
                | "were"
                | "also"
                | "still"
                | "just"
                | "only"
                | "not"
                | "never"
        ) || word.ends_with("ly")
        {
            continue;
        }
        return matches!(
            word,
            "you"
                | "we"
                | "they"
                | "employees"
                | "staff"
                | "everyone"
                | "engineers"
                | "developers"
                | "people"
                | "team"
                | "teams"
                | "company"
                | "employer"
                | "organization"
                | "organizations"
        );
    }
    false
}

fn passive_or_provider(texts: &[&str], index: usize) -> bool {
    let mut at = index;
    let mut looked = 0;
    while at > 0 && looked < 4 {
        at -= 1;
        looked += 1;
        let word = texts[at];
        if matches!(
            word,
            "will"
                | "would"
                | "can"
                | "could"
                | "may"
                | "might"
                | "should"
                | "also"
                | "still"
                | "just"
                | "only"
                | "not"
                | "never"
        ) || word.ends_with("ly")
        {
            continue;
        }
        if matches!(word, "is" | "are" | "be" | "being" | "been" | "was" | "were") {
            return at == 0 || !matches!(texts[at - 1], "that" | "which" | "who" | "where" | "when");
        }
        return matches!(word, "we" | "company" | "employer" | "organization" | "organizations");
    }
    false
}

fn receipt_noun(texts: &[&str], index: usize) -> bool {
    let mut at = index;
    let mut looked = 0;
    while at > 0 && looked < 3 {
        at -= 1;
        looked += 1;
        match texts[at] {
            "a" | "an" | "the" | "your" | "our" => continue,
            "receive" | "receives" | "received" | "receiving" | "get" | "gets" | "getting" | "offer" | "offers"
            | "offered" | "provide" | "provides" | "provided" | "include" | "includes" | "including" | "eligible"
            | "for" => return true,
            _ => return false,
        }
    }
    false
}

fn cue_distance(unit: &Range<usize>, cue: &Range<usize>) -> usize {
    if cue.end <= unit.start {
        unit.start - cue.end
    } else {
        cue.start.saturating_sub(unit.end)
    }
}

fn propagate_cues(units: &mut [Unit]) {
    let mut start = 0;
    while start < units.len() {
        let mut end = start;
        while end + 1 < units.len() && units[end].link_next {
            end += 1;
        }
        let mut families = 0u8;
        for unit in &units[start..=end] {
            if unit.cues.preferred {
                families |= 1;
            }
            if unit.cues.required {
                families |= 2;
            }
            if unit.cues.will {
                families |= 4;
            }
            if unit.cues.action {
                families |= 8;
            }
        }
        if families.count_ones() == 1 {
            for unit in &mut units[start..=end] {
                let uncued = !(unit.cues.preferred || unit.cues.required || unit.cues.will || unit.cues.action);
                if uncued {
                    match families {
                        1 => unit.cues.preferred = true,
                        2 => unit.cues.required = true,
                        4 => unit.cues.will = true,
                        8 => unit.cues.action = true,
                        _ => {}
                    }
                }
            }
        }
        start = end + 1;
    }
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

fn ambiguous_term(term: &str) -> bool {
    matches!(term, "Go" | "R" | "C" | "Rust")
}

fn ambiguous_seed(seed_key: Option<&str>, term: &str, surface: &str) -> bool {
    match seed_key {
        Some(seed) => matches!(seed, "go" | "rust" | "c" | "r") && surface.eq_ignore_ascii_case(seed),
        None => ambiguous_term(term),
    }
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

fn phrase_ranges(words: &[Word], phrases: &[&[&str]]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for phrase in phrases {
        if phrase.is_empty() || words.len() < phrase.len() {
            continue;
        }
        for start in 0..=words.len() - phrase.len() {
            let matches = phrase
                .iter()
                .enumerate()
                .all(|(offset, part)| words[start + offset].text == **part);
            if matches {
                let range = words[start].start..words[start + phrase.len() - 1].end;
                if !ranges.contains(&range) {
                    ranges.push(range);
                }
            }
        }
    }
    ranges
}

fn contains_sequence(words: &[&str], phrase: &[&str]) -> bool {
    if phrase.is_empty() || words.len() < phrase.len() {
        return false;
    }
    (0..=words.len() - phrase.len()).any(|start| {
        phrase
            .iter()
            .enumerate()
            .all(|(offset, part)| words[start + offset] == *part)
    })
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
    if phrase.is_empty() || words.len() < phrase.len() {
        return None;
    }
    words
        .iter()
        .zip(phrase)
        .all(|(word, part)| word.text == *part)
        .then(|| words[0].start..words[phrase.len() - 1].end)
}

fn suffix_range(words: &[&Word], phrase: &[&str]) -> Option<Range<usize>> {
    if phrase.is_empty() || words.len() < phrase.len() {
        return None;
    }
    let start = words.len() - phrase.len();
    words[start..]
        .iter()
        .zip(phrase)
        .all(|(word, part)| word.text == *part)
        .then(|| words[start].start..words[words.len() - 1].end)
}

fn historical_cue_range(words: &[Word], unit: &Range<usize>) -> Option<Range<usize>> {
    let before: Vec<&Word> = words.iter().filter(|word| word.end <= unit.start).collect();
    let after: Vec<&Word> = words.iter().filter(|word| word.start >= unit.end).collect();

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

fn historical_cue(words: &[Word], unit: &Range<usize>) -> bool {
    historical_cue_range(words, unit).is_some()
}

fn negation_cue_range(words: &[Word], unit: &Range<usize>) -> Option<Range<usize>> {
    let before: Vec<&Word> = words.iter().filter(|word| word.end <= unit.start).collect();
    let after: Vec<&Word> = words.iter().filter(|word| word.start >= unit.end).collect();
    let before_tail = &before[before.len().saturating_sub(6)..];
    let after_head = &after[..after.len().min(7)];

    const AFTER: &[&[&str]] = &[
        &["not", "required"],
        &["not", "require"],
        &["not", "requires"],
        &["not", "necessary"],
        &["not", "needed"],
        &["not", "need"],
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

fn negation_cue(words: &[Word], unit: &Range<usize>) -> bool {
    negation_cue_range(words, unit).is_some()
}

pub(super) fn exclusion_cue_spans(text: &str, field: Field, term_span: &Range<usize>) -> Vec<Range<usize>> {
    let context = FieldContext::new(text, field);
    let sentence = context.sentence_at(term_span);
    let sentence_text = &text[sentence.clone()];
    let term_relative = term_span.start - sentence.start..term_span.end - sentence.start;
    let sentence_words = words(sentence_text);
    let (segment_start, segment_end) = segment_bounds(sentence_text, &term_relative, &sentence_words);
    let segment_words = words(&sentence_text[segment_start..segment_end]);
    let unit = term_relative.start - segment_start..term_relative.end - segment_start;
    let mut spans = Vec::new();
    for range in [
        historical_cue_range(&segment_words, &unit),
        negation_cue_range(&segment_words, &unit),
    ]
    .into_iter()
    .flatten()
    {
        let offset = sentence.start + segment_start;
        spans.push(offset + range.start..offset + range.end);
    }
    spans
}

fn technical_sense(
    seed_key: Option<&str>,
    surface: &str,
    sentence: &str,
    span: &Range<usize>,
    section: Option<SectionKind>,
) -> bool {
    let sentence_words = words(sentence);
    let before: Vec<&str> = sentence_words
        .iter()
        .filter(|word| word.end <= span.start)
        .map(|word| word.text.as_str())
        .collect();
    let after: Vec<&str> = sentence_words
        .iter()
        .filter(|word| word.start >= span.end)
        .map(|word| word.text.as_str())
        .collect();
    let near_before = &before[before.len().saturating_sub(6)..];
    let near_after = &after[..after.len().min(8)];
    let all: Vec<&str> = sentence_words.iter().map(|word| word.text.as_str()).collect();
    let demand_section = matches!(
        section,
        Some(SectionKind::Required | SectionKind::Preferred | SectionKind::Responsibility)
    );
    let lowercase_surface = surface.chars().all(|ch| !ch.is_uppercase());

    match seed_key {
        Some("go") => {
            if surface.eq_ignore_ascii_case("golang") {
                return true;
            }
            let preceding_tech = near_before
                .last()
                .is_some_and(|word| matches!(*word, "in" | "with" | "using" | "via" | "language"));
            let tech_after = near_after.iter().any(|word| {
                matches!(
                    *word,
                    "developer"
                        | "engineer"
                        | "engineers"
                        | "programming"
                        | "code"
                        | "services"
                        | "apis"
                        | "backend"
                        | "golang"
                        | "goroutines"
                        | "modules"
                        | "experience"
                        | "skills"
                        | "stack"
                        | "runtime"
                )
            });
            let preceding_verb = near_before.last().is_some_and(|word| {
                matches!(
                    *word,
                    "we" | "you"
                        | "they"
                        | "i"
                        | "let"
                        | "lets"
                        | "to"
                        | "can"
                        | "will"
                        | "would"
                        | "should"
                        | "could"
                        | "must"
                        | "may"
                        | "might"
                        | "please"
                        | "not"
                        | "never"
                        | "always"
                        | "doesn"
                        | "don"
                        | "didn"
                        | "did"
                )
            });
            let following_verb = near_after.first().is_some_and(|word| {
                matches!(
                    *word,
                    "the"
                        | "to"
                        | "for"
                        | "through"
                        | "beyond"
                        | "with"
                        | "further"
                        | "faster"
                        | "fast"
                        | "ahead"
                        | "back"
                        | "live"
                        | "out"
                        | "over"
                        | "into"
                        | "up"
                        | "down"
                        | "on"
                        | "off"
                        | "by"
                        | "from"
                        | "above"
                        | "around"
                        | "home"
                        | "get"
                        | "about"
                        | "extra"
                )
            });
            let extra_mile = contains_sequence(&all, &["extra", "mile"]);
            if extra_mile && !tech_after && !preceding_tech {
                return false;
            }
            if (preceding_verb || following_verb) && !preceding_tech && !tech_after {
                return false;
            }
            preceding_tech || tech_after || demand_section || !lowercase_surface
        }
        Some("rust") => {
            let metal_context = near_before.last().is_some_and(|word| {
                matches!(
                    *word,
                    "prevent" | "remove" | "removing" | "clean" | "cleaning" | "paint" | "painting" | "treat"
                )
            }) || near_after
                .first()
                .is_some_and(|word| matches!(*word, "prevention" | "removal" | "treatment"))
                || near_before
                    .iter()
                    .rev()
                    .take(3)
                    .chain(near_after.iter().take(3))
                    .any(|word| {
                        matches!(
                            *word,
                            "metal"
                                | "metals"
                                | "steel"
                                | "iron"
                                | "corrosion"
                                | "oxide"
                                | "rusting"
                                | "rusty"
                                | "weathering"
                                | "alloy"
                        )
                    });
            let tech_context = near_before
                .last()
                .is_some_and(|word| matches!(*word, "in" | "with" | "using" | "via" | "language"))
                || near_after.iter().any(|word| {
                    matches!(
                        *word,
                        "developer"
                            | "engineer"
                            | "engineers"
                            | "programming"
                            | "code"
                            | "services"
                            | "backend"
                            | "systems"
                            | "cargo"
                            | "ownership"
                            | "lifetimes"
                            | "async"
                            | "tokio"
                            | "skills"
                            | "experience"
                            | "stack"
                            | "runtime"
                            | "required"
                            | "preferred"
                            | "plus"
                    )
                });
            if metal_context && !tech_context {
                return false;
            }
            if lowercase_surface && !tech_context && !demand_section {
                return false;
            }
            true
        }
        Some("c") => {
            if near_before.last().is_some_and(|word| {
                matches!(
                    *word,
                    "vitamin"
                        | "hepatitis"
                        | "plan"
                        | "option"
                        | "grade"
                        | "class"
                        | "section"
                        | "schedule"
                        | "appendix"
                        | "temperature"
                        | "type"
                )
            }) {
                return false;
            }
            let tech_before = near_before
                .last()
                .is_some_and(|word| matches!(*word, "in" | "using" | "with" | "language"));
            let tech_after = near_after.iter().any(|word| {
                matches!(
                    *word,
                    "developer"
                        | "engineer"
                        | "engineers"
                        | "programming"
                        | "code"
                        | "language"
                        | "compiler"
                        | "skills"
                        | "experience"
                        | "required"
                        | "preferred"
                        | "plus"
                )
            });
            let neighbor = sentence.contains("C++") || sentence.contains("C#");
            if lowercase_surface {
                tech_before || tech_after || neighbor || demand_section
            } else {
                true
            }
        }
        Some("r") => {
            let after_slice = &sentence[span.end.min(sentence.len())..];
            let next_char = after_slice.trim_start().chars().next();
            let nontechnical = near_before.last().is_some_and(|word| {
                matches!(
                    *word,
                    "vitamin"
                        | "plan"
                        | "option"
                        | "grade"
                        | "class"
                        | "section"
                        | "value"
                        | "squared"
                        | "number"
                        | "factor"
                )
            }) || next_char == Some('&')
                || sentence.to_ascii_lowercase().contains("r&d");
            if nontechnical {
                return false;
            }
            let tech_before = near_before
                .last()
                .is_some_and(|word| matches!(*word, "in" | "using" | "with" | "language"));
            let tech_after = near_after.iter().any(|word| {
                matches!(
                    *word,
                    "developer"
                        | "engineer"
                        | "engineers"
                        | "programming"
                        | "code"
                        | "language"
                        | "studio"
                        | "packages"
                        | "skills"
                        | "experience"
                        | "required"
                        | "preferred"
                        | "plus"
                )
            });
            if lowercase_surface {
                tech_before || tech_after || demand_section
            } else {
                true
            }
        }
        _ => true,
    }
}

pub fn same_passage(left: &Passage, right: &Passage) -> bool {
    left.field == right.field
        && left.span == right.span
        && left.version == right.version
        && left.intent == right.intent
        && left.group == right.group
}

pub fn push_passage(passages: &mut Vec<Passage>, passage: Passage) {
    if !passages.iter().any(|existing| same_passage(existing, &passage)) {
        passages.push(passage);
    }
}

pub fn aggregate_intent(passages: &[Passage]) -> Intent {
    if passages.is_empty() {
        return Intent::Mention;
    }
    let has = |intent: Intent| passages.iter().any(|passage| passage.intent == intent);
    if has(Intent::Review) {
        return Intent::Review;
    }
    for (index, passage) in passages.iter().enumerate() {
        for other in &passages[index + 1..] {
            if key(&passage.excerpt) == key(&other.excerpt) && passage.intent != other.intent {
                return Intent::Review;
            }
        }
    }
    let excluded = has(Intent::Excluded);
    let required = has(Intent::Required);
    let alternative = has(Intent::Alternative);
    let preferred = has(Intent::Preferred);
    let responsibility = has(Intent::Responsibility);
    if excluded && (required || alternative || responsibility) {
        return Intent::Review;
    }
    if required {
        Intent::Required
    } else if alternative {
        Intent::Alternative
    } else if preferred {
        Intent::Preferred
    } else if responsibility {
        Intent::Responsibility
    } else if excluded {
        Intent::Excluded
    } else {
        Intent::Mention
    }
}

pub fn select_passages(passages: Vec<Passage>, aggregate: Intent) -> Vec<Passage> {
    if passages.len() <= 5 {
        return passages;
    }
    let priority = |intent: Intent| -> u8 {
        if intent == aggregate {
            0
        } else {
            match intent {
                Intent::Required => 1,
                Intent::Alternative => 2,
                Intent::Preferred => 3,
                Intent::Responsibility => 4,
                Intent::Review => 5,
                Intent::Excluded => 6,
                Intent::Mention => 7,
            }
        }
    };
    let mut order: Vec<usize> = (0..passages.len()).collect();
    order.sort_by_key(|&index| (priority(passages[index].intent), index));
    let mut selected: Vec<usize> = Vec::new();
    let mut seen_intents: Vec<Intent> = Vec::new();
    for &index in &order {
        let intent = passages[index].intent;
        if selected.len() < 5 && !seen_intents.contains(&intent) {
            seen_intents.push(intent);
            selected.push(index);
        }
    }
    for index in order {
        if selected.len() == 5 {
            break;
        }
        if !selected.contains(&index) {
            selected.push(index);
        }
    }
    selected.sort_unstable();
    selected.into_iter().map(|index| passages[index].clone()).collect()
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
        "not needed",
        "no longer using",
        "no longer used",
        "no longer required",
        "no longer needed",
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

impl<'a> FieldContext<'a> {
    fn new(text: &'a str, field: Field) -> Self {
        let clauses = clause_ranges(text, field);
        if field == Field::Title {
            return Self {
                text,
                clauses,
                lines: Vec::new(),
            };
        }

        let mut raw_lines: Vec<(Range<usize>, bool)> = Vec::new();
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
        let mut current_heading: Option<Range<usize>> = None;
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

            if let Some((prefix, kind)) = inline {
                current_heading = Some(prefix.clone());
                current_section = Some(kind);
                lines.push(LineInfo {
                    range: range.clone(),
                    heading: Some(prefix),
                    section: Some(kind),
                    is_heading_line: false,
                });
            } else if !*is_bullet && (semantic.is_some() || ((trailing_colon || followed_by_bullet) && heading_like)) {
                current_heading = Some(range.clone());
                current_section = semantic;
                lines.push(LineInfo {
                    range: range.clone(),
                    heading: None,
                    section: semantic,
                    is_heading_line: true,
                });
            } else {
                lines.push(LineInfo {
                    range: range.clone(),
                    heading: current_heading.clone(),
                    section: current_section,
                    is_heading_line: false,
                });
            }
        }

        Self { text, clauses, lines }
    }

    fn line_at(&self, offset: usize) -> Option<&LineInfo> {
        self.lines
            .iter()
            .find(|line| line.range.start <= offset && offset < line.range.end)
    }

    fn sentence_at(&self, span: &Range<usize>) -> Range<usize> {
        let clause = self
            .clauses
            .iter()
            .find(|range| range.start <= span.start && span.end <= range.end)
            .cloned()
            .unwrap_or_else(|| span.clone());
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

fn is_bullet_line(line: &str) -> bool {
    line.starts_with('•') || line.starts_with("- ") || line.starts_with("* ") || line == "-" || line == "*"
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

pub(super) struct Atom {
    key: String,
    pub(super) start: usize,
    pub(super) end: usize,
}

pub(super) fn atoms(text: &str) -> Vec<Atom> {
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

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || is_combining_mark(ch)
}

pub(super) fn find_atoms(haystack: &[Atom], needle: &[Atom]) -> Vec<usize> {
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
