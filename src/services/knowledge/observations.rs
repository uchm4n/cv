use serde_json::Value;

use crate::models::{Intent, JobPayload, Observation};

use super::context::{atoms, canonical_category, exclusion_cue_spans, find_atoms};
use super::{Catalog, Field, classify};

const MAX_OBSERVATIONS: usize = 32;
const MAX_TERM_CHARS: usize = 96;
const MAX_CATEGORY_CHARS: usize = 64;
const MAX_EVIDENCE_CHARS: usize = 320;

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

    let mut occurrences = Vec::new();
    for (field, text) in field_texts(job) {
        let field_atoms = atoms(text);
        for evidence_start in find_atoms(&field_atoms, &evidence_atoms) {
            let evidence_end = evidence_start + evidence_atoms.len();
            let evidence_span = field_atoms[evidence_start].start..field_atoms[evidence_end - 1].end;
            for offset in find_atoms(&field_atoms[evidence_start..evidence_end], &term_atoms) {
                let term_start = evidence_start + offset;
                let term_end = term_start + term_atoms.len();
                let term_span = field_atoms[term_start].start..field_atoms[term_end - 1].end;
                occurrences.push((field, evidence_span.clone(), term_span));
            }
        }
    }

    if occurrences.is_empty() {
        return None;
    }

    for (field, evidence_span, term_span) in &occurrences {
        let text = field_text(job, *field)?;
        if exclusion_cue_spans(text, *field, term_span)
            .iter()
            .any(|cue| evidence_span.start > cue.start || cue.end > evidence_span.end)
        {
            return None;
        }
    }

    let (first_field, first_span, _) = &occurrences[0];
    let source_evidence = field_text(job, *first_field)?.get(first_span.clone())?.to_string();
    let category = canonical_category(category);
    let provisional = Observation {
        term: term.to_string(),
        category: category.clone(),
        intent,
        evidence: source_evidence.clone(),
    };
    let finding = classify(&Catalog::default(), job, std::slice::from_ref(&provisional))
        .into_iter()
        .next()?;

    Some(Observation {
        term: term.to_string(),
        category,
        intent: finding.intent,
        evidence: source_evidence,
    })
}

fn field_texts(job: &JobPayload) -> [(Field, &str); 2] {
    [
        (Field::Title, job.title.as_deref().unwrap_or_default()),
        (Field::Description, job.description.as_deref().unwrap_or_default()),
    ]
}

fn field_text(job: &JobPayload, field: Field) -> Option<&str> {
    match field {
        Field::Title => job.title.as_deref(),
        Field::Description => job.description.as_deref(),
    }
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
