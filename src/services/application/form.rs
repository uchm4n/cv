use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::services::application::ApplyError;
use crate::services::application::browser::{
    ApplyBrowser, Element, FieldState, FieldValue, PageSnapshot, UploadOutcome, is_consent_element, normalize_option,
};
use crate::services::application::documents::DocKind;
use crate::services::job_scan::ai::{AiClient, AiError};

pub const PLAN_PROMPT: &str = include_str!("prompts/plan.md");

const FIELD_KINDS: [&str; 10] = [
    "text", "email", "tel", "url", "textarea", "select", "checkbox", "radio", "file", "password",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Fill,
    Check,
    Upload,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlanField {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub action: PlanAction,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FormPlan {
    pub fields: Vec<PlanField>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlannedWrite {
    Text { reference: u32, value: String },
    Select { reference: u32, value: String },
    Check { reference: u32, checked: bool },
    Upload { reference: u32, kind: DocKind },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnresolvedField {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub label: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct ValidatedPlan {
    pub writes: Vec<PlannedWrite>,
    pub unresolved: Vec<UnresolvedField>,
}

#[derive(Clone, Debug)]
pub struct ExecutedPlan {
    pub filled: usize,
    pub unresolved: Vec<UnresolvedField>,
    pub snapshot: PageSnapshot,
    pub cancelled: bool,
}

#[derive(Serialize)]
struct InventoryField<'a> {
    #[serde(rename = "ref")]
    reference: u32,
    html: &'a str,
    kind: &'a str,
    label: &'a str,
    nearby: &'a str,
    section: Option<&'a str>,
    group_label: Option<&'a str>,
    name: Option<&'a str>,
    required: bool,
    hidden: bool,
    value: Option<&'a str>,
    checked: bool,
    options: &'a [String],
}

#[derive(Serialize)]
struct InventoryGroup<'a> {
    form_index: u32,
    fields: Vec<InventoryField<'a>>,
}

pub fn inventory_prompt(snapshot: &PageSnapshot) -> String {
    let mut groups: Vec<InventoryGroup> = Vec::new();

    for element in &snapshot.elements {
        if !FIELD_KINDS.contains(&element.kind.as_str()) {
            continue;
        }

        let field = InventoryField {
            reference: element.reference,
            html: &element.html,
            kind: &element.kind,
            label: &element.label,
            nearby: &element.nearby,
            section: element.section.as_deref(),
            group_label: element.group_label.as_deref(),
            name: element.name.as_deref(),
            required: element.required,
            hidden: element.hidden,
            value: element.value.as_deref(),
            checked: element.checked,
            options: &element.options,
        };

        match groups.iter_mut().find(|group| group.form_index == element.form_index) {
            Some(group) => group.fields.push(field),
            None => groups.push(InventoryGroup {
                form_index: element.form_index,
                fields: vec![field],
            }),
        }
    }

    let inventory = serde_json::to_string_pretty(&groups).unwrap_or_else(|_| "[]".into());

    format!(
        "FORM INVENTORY (JSON):\n{inventory}\n\nVISIBLE PAGE TEXT:\n{}",
        snapshot.text
    )
}

pub fn has_planner_fields(snapshot: &PageSnapshot) -> bool {
    snapshot
        .elements
        .iter()
        .any(|element| FIELD_KINDS.contains(&element.kind.as_str()))
}

fn answerable_required_kind(kind: &str) -> bool {
    matches!(
        kind,
        "text" | "email" | "tel" | "url" | "textarea" | "select" | "checkbox" | "radio"
    )
}

fn gap_label(element: &Element) -> String {
    let label = element.label.trim();
    if label.is_empty() {
        format!("Field {}", element.reference)
    } else {
        label.to_string()
    }
}

fn radio_group_key(element: &Element) -> (u32, String) {
    let group = element
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            element
                .group_label
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
        })
        .unwrap_or_default();

    (element.form_index, group.to_string())
}

pub fn required_gaps(snapshot: &PageSnapshot) -> Vec<String> {
    let checked_radios: HashSet<(u32, String)> = snapshot
        .elements
        .iter()
        .filter(|element| element.kind == "radio" && element.checked)
        .map(radio_group_key)
        .collect();

    let mut gaps = Vec::new();
    let mut seen_labels = HashSet::new();
    let mut seen_radio_groups = HashSet::new();

    for element in &snapshot.elements {
        if !element.required || !answerable_required_kind(&element.kind) || is_consent_element(element) {
            continue;
        }

        let label = match element.kind.as_str() {
            "text" | "email" | "tel" | "url" | "textarea" | "select" => {
                if element.value.as_deref().is_some_and(|value| !value.trim().is_empty()) {
                    continue;
                }
                gap_label(element)
            }
            "checkbox" => {
                if element.checked {
                    continue;
                }
                gap_label(element)
            }
            "radio" => {
                let key = radio_group_key(element);
                if !seen_radio_groups.insert(key.clone()) || checked_radios.contains(&key) {
                    continue;
                }
                element
                    .group_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| gap_label(element))
            }
            _ => continue,
        };

        if seen_labels.insert(label.clone()) {
            gaps.push(label);
        }
    }

    gaps
}

pub async fn plan_form(ai: &AiClient, system: &str, snapshot: &PageSnapshot) -> Result<FormPlan, AiError> {
    let system = format!("{}\n\n{}", system, PLAN_PROMPT.trim());
    ai.generate::<FormPlan>(&system, inventory_prompt(snapshot)).await
}

pub fn validate_plan(snapshot: &PageSnapshot, plan: FormPlan) -> ValidatedPlan {
    let mut validated = ValidatedPlan::default();
    let mut first: HashMap<u32, &PlanField> = HashMap::new();
    let mut seen_refs = HashSet::new();

    for field in &plan.fields {
        first.entry(field.reference).or_insert(field);
    }

    let snapshot_refs: HashSet<u32> = snapshot.elements.iter().map(|element| element.reference).collect();

    for element in &snapshot.elements {
        if matches!(element.kind.as_str(), "button" | "link" | "other") {
            continue;
        }

        if element.kind == "password" || is_consent_element(element) {
            continue;
        }

        let reference = element.reference;
        let label = if element.label.trim().is_empty() {
            format!("Field {reference}")
        } else {
            element.label.clone()
        };
        let unresolved = |reason: &str| UnresolvedField {
            reference,
            label: label.clone(),
            reason: reason.into(),
        };

        let Some(entry) = first.get(&reference).copied() else {
            validated.unresolved.push(unresolved("Not covered by the form plan."));
            continue;
        };

        match entry.action {
            PlanAction::Fill => match element.kind.as_str() {
                "text" | "email" | "tel" | "url" | "textarea" => match non_empty(entry.value.as_deref()) {
                    Some(value) => validated.writes.push(PlannedWrite::Text {
                        reference,
                        value: value.to_string(),
                    }),
                    None => validated
                        .unresolved
                        .push(unresolved("The plan returned an empty value.")),
                },
                "select" => match non_empty(entry.value.as_deref()) {
                    Some(value) if element.tag == "select" => {
                        let wanted = normalize_option(value);
                        match element.options.iter().find(|option| normalize_option(option) == wanted) {
                            Some(option) => validated.writes.push(PlannedWrite::Select {
                                reference,
                                value: option.clone(),
                            }),
                            None => validated.unresolved.push(unresolved("No matching option.")),
                        }
                    }
                    Some(value) => validated.writes.push(PlannedWrite::Select {
                        reference,
                        value: value.to_string(),
                    }),
                    None => validated
                        .unresolved
                        .push(unresolved("The plan returned an empty value.")),
                },
                "checkbox" | "radio" => validated
                    .unresolved
                    .push(unresolved("Checkbox or radio needs checked, not a value.")),
                "file" => validated
                    .unresolved
                    .push(unresolved("File fields need upload, not a value.")),
                _ => validated
                    .unresolved
                    .push(unresolved("The plan action does not apply to this field.")),
            },
            PlanAction::Check => match element.kind.as_str() {
                "checkbox" => match entry.checked {
                    Some(true) => validated.writes.push(PlannedWrite::Check {
                        reference,
                        checked: true,
                    }),
                    Some(false) if element.checked => validated.writes.push(PlannedWrite::Check {
                        reference,
                        checked: false,
                    }),
                    Some(false) => {}
                    None => validated
                        .unresolved
                        .push(unresolved("The plan did not say whether to check this field.")),
                },
                "radio" => match entry.checked {
                    Some(true) => validated.writes.push(PlannedWrite::Check {
                        reference,
                        checked: true,
                    }),
                    Some(false) => {}
                    None => validated
                        .unresolved
                        .push(unresolved("The plan did not say whether to check this field.")),
                },
                _ => validated
                    .unresolved
                    .push(unresolved("The plan action does not apply to this field.")),
            },
            PlanAction::Upload => {
                if element.kind != "file" {
                    validated
                        .unresolved
                        .push(unresolved("Upload does not apply to this field."));
                } else {
                    match non_empty(entry.value.as_deref())
                        .map(str::to_ascii_lowercase)
                        .as_deref()
                    {
                        Some("cv") => validated.writes.push(PlannedWrite::Upload {
                            reference,
                            kind: DocKind::Cv,
                        }),
                        Some("cover_letter") => validated.writes.push(PlannedWrite::Upload {
                            reference,
                            kind: DocKind::CoverLetter,
                        }),
                        _ => validated
                            .unresolved
                            .push(unresolved("Upload must be cv or cover_letter.")),
                    }
                }
            }
            PlanAction::Skip => {
                let reason = entry
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("Left for the human.");
                validated.unresolved.push(unresolved(reason));
            }
        }
    }

    for field in &plan.fields {
        if !seen_refs.insert(field.reference) {
            continue;
        }

        if !snapshot_refs.contains(&field.reference) {
            validated.unresolved.push(UnresolvedField {
                reference: field.reference,
                label: "Unknown field".into(),
                reason: "The plan refers to a control that is not on the page.".into(),
            });
        }
    }

    validated
}

impl PlannedWrite {
    fn reference(&self) -> u32 {
        match self {
            Self::Text { reference, .. }
            | Self::Select { reference, .. }
            | Self::Check { reference, .. }
            | Self::Upload { reference, .. } => *reference,
        }
    }

    fn set_reference(&mut self, new_reference: u32) {
        match self {
            Self::Text { reference, .. }
            | Self::Select { reference, .. }
            | Self::Check { reference, .. }
            | Self::Upload { reference, .. } => *reference = new_reference,
        }
    }
}

type IdentityKey<'a> = (
    u32,
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
);

fn identity_key(element: &Element) -> IdentityKey<'_> {
    (
        element.form_index,
        element.kind.as_str(),
        element.tag.as_str(),
        element.name.as_deref(),
        element.dom_id.as_deref(),
        element.label.as_str(),
        element.group_label.as_deref(),
        element.section.as_deref(),
    )
}

pub fn relocate_reference(original: &PageSnapshot, fresh: &PageSnapshot, reference: u32) -> Option<u32> {
    let index = original
        .elements
        .iter()
        .position(|element| element.reference == reference)?;
    let key = identity_key(&original.elements[index]);
    let occurrence = original.elements[..index]
        .iter()
        .filter(|element| identity_key(element) == key)
        .count();

    fresh
        .elements
        .iter()
        .filter(|element| identity_key(element) == key)
        .nth(occurrence)
        .map(|element| element.reference)
}

pub async fn execute_plan<C, Fut>(
    browser: &mut ApplyBrowser,
    original: &PageSnapshot,
    plan: ValidatedPlan,
    uploads: &HashMap<DocKind, PathBuf>,
    mut cancelled: C,
) -> Result<ExecutedPlan, ApplyError>
where
    C: FnMut() -> Fut + Send,
    Fut: std::future::Future<Output = bool> + Send,
{
    let mut current = original.clone();
    let mut unresolved = plan.unresolved;
    let mut pending: VecDeque<PlannedWrite> = plan.writes.into();
    let mut filled = 0usize;
    let mut stopped = false;

    'writes: while let Some(mut write) = pending.pop_front() {
        if cancelled().await {
            stopped = true;
            break;
        }

        if !browser.element_is_connected(write.reference()).await? {
            let fresh = browser.snapshot().await?;
            match relocate_after_snapshot(&mut current, fresh, &mut write, &mut pending, &mut unresolved) {
                SnapshotOutcome::Relocated => {}
                SnapshotOutcome::Lost => continue,
                SnapshotOutcome::PageChanged => break,
            }
        }

        let mut attempt = 0;
        loop {
            if cancelled().await {
                stopped = true;
                break 'writes;
            }

            attempt += 1;

            match perform_write(browser, &current, &write, uploads).await? {
                WriteOutcome::MissingUpload => {
                    unresolved.push(unresolved_field(
                        &current,
                        write.reference(),
                        "Prepare the document first.",
                    ));
                    break;
                }
                WriteOutcome::UnmatchedOption => {
                    unresolved.push(unresolved_field(
                        &current,
                        write.reference(),
                        "No matching option on the page.",
                    ));
                    break;
                }
                WriteOutcome::Detached => {
                    if attempt >= 2 {
                        let reason = if matches!(write, PlannedWrite::Upload { .. }) {
                            "The file was not attached."
                        } else {
                            "The field could not be filled."
                        };
                        unresolved.push(unresolved_field(&current, write.reference(), reason));
                        break;
                    }

                    let fresh = browser.snapshot().await?;
                    match relocate_after_snapshot(&mut current, fresh, &mut write, &mut pending, &mut unresolved) {
                        SnapshotOutcome::Relocated => continue,
                        SnapshotOutcome::Lost => break,
                        SnapshotOutcome::PageChanged => break 'writes,
                    }
                }
                WriteOutcome::Performed => {}
            }

            browser
                .wait_until_quiet(Duration::from_millis(120), Duration::from_millis(1000))
                .await?;

            let mut state = browser.read_field(write.reference()).await?;
            if !state.connected {
                let fresh = browser.snapshot().await?;
                match relocate_after_snapshot(&mut current, fresh, &mut write, &mut pending, &mut unresolved) {
                    SnapshotOutcome::Relocated => {
                        state = browser.read_field(write.reference()).await?;
                    }
                    SnapshotOutcome::Lost => break,
                    SnapshotOutcome::PageChanged => break 'writes,
                }
            }

            if write_verified(&current, &write, &state) {
                filled += 1;
                break;
            }

            if attempt >= 2 {
                let reason = if matches!(write, PlannedWrite::Upload { .. }) {
                    "The file was not attached."
                } else {
                    "The field did not keep the value."
                };
                unresolved.push(unresolved_field(&current, write.reference(), reason));
                break;
            }

            let fresh = browser.snapshot().await?;
            match relocate_after_snapshot(&mut current, fresh, &mut write, &mut pending, &mut unresolved) {
                SnapshotOutcome::Relocated => {}
                SnapshotOutcome::Lost => break,
                SnapshotOutcome::PageChanged => break 'writes,
            }
        }
    }

    let snapshot = if stopped { current } else { browser.snapshot().await? };
    Ok(ExecutedPlan {
        filled,
        unresolved,
        snapshot,
        cancelled: stopped,
    })
}

enum SnapshotOutcome {
    Relocated,
    Lost,
    PageChanged,
}

fn relocate_after_snapshot(
    current: &mut PageSnapshot,
    fresh: PageSnapshot,
    write: &mut PlannedWrite,
    remaining: &mut VecDeque<PlannedWrite>,
    unresolved: &mut Vec<UnresolvedField>,
) -> SnapshotOutcome {
    if fresh.url != current.url {
        unresolved.push(unresolved_field(
            current,
            write.reference(),
            "The page changed while filling the form.",
        ));
        while let Some(item) = remaining.pop_front() {
            unresolved.push(unresolved_field(
                current,
                item.reference(),
                "The page changed while filling the form.",
            ));
        }
        *current = fresh;
        return SnapshotOutcome::PageChanged;
    }

    let mut lost = false;
    match relocate_reference(current, &fresh, write.reference()) {
        Some(reference) => write.set_reference(reference),
        None => {
            unresolved.push(unresolved_field(
                current,
                write.reference(),
                "The field changed on the page and could not be found again.",
            ));
            lost = true;
        }
    }

    let mut kept = VecDeque::with_capacity(remaining.len());
    while let Some(mut item) = remaining.pop_front() {
        match relocate_reference(current, &fresh, item.reference()) {
            Some(reference) => {
                item.set_reference(reference);
                kept.push_back(item);
            }
            None => unresolved.push(unresolved_field(
                current,
                item.reference(),
                "The field changed on the page and could not be found again.",
            )),
        }
    }
    *remaining = kept;
    *current = fresh;

    if lost {
        SnapshotOutcome::Lost
    } else {
        SnapshotOutcome::Relocated
    }
}

fn unresolved_field(snapshot: &PageSnapshot, reference: u32, reason: &str) -> UnresolvedField {
    let label = snapshot
        .elements
        .iter()
        .find(|element| element.reference == reference)
        .map(|element| element.label.trim())
        .filter(|label| !label.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Field {reference}"));

    UnresolvedField {
        reference,
        label,
        reason: reason.into(),
    }
}

enum WriteOutcome {
    Performed,
    MissingUpload,
    UnmatchedOption,
    Detached,
}

fn fill_outcome(report: crate::services::application::browser::FillReport) -> WriteOutcome {
    if report.filled > 0 && report.errors.is_empty() {
        WriteOutcome::Performed
    } else {
        WriteOutcome::Detached
    }
}

async fn perform_write(
    browser: &mut ApplyBrowser,
    current: &PageSnapshot,
    write: &PlannedWrite,
    uploads: &HashMap<DocKind, PathBuf>,
) -> Result<WriteOutcome, ApplyError> {
    match write {
        PlannedWrite::Text { reference, value } => {
            let report = browser
                .fill_fields(&[FieldValue {
                    reference: *reference,
                    value: Some(value.clone()),
                    checked: None,
                }])
                .await?;
            return Ok(fill_outcome(report));
        }
        PlannedWrite::Select { reference, value } => {
            let aria_combobox = current
                .elements
                .iter()
                .any(|element| element.reference == *reference && element.kind == "select" && element.tag != "select");
            if aria_combobox {
                if !browser.choose_option(*reference, value).await? {
                    return Ok(WriteOutcome::UnmatchedOption);
                }
                return Ok(WriteOutcome::Performed);
            }

            let report = browser
                .fill_fields(&[FieldValue {
                    reference: *reference,
                    value: Some(value.clone()),
                    checked: None,
                }])
                .await?;
            return Ok(fill_outcome(report));
        }
        PlannedWrite::Check { reference, checked } => {
            let report = browser
                .fill_fields(&[FieldValue {
                    reference: *reference,
                    value: None,
                    checked: Some(*checked),
                }])
                .await?;
            return Ok(fill_outcome(report));
        }
        PlannedWrite::Upload { reference, kind } => {
            let Some(path) = uploads.get(kind) else {
                return Ok(WriteOutcome::MissingUpload);
            };
            match browser.upload(*reference, path).await? {
                UploadOutcome::Uploaded => {}
                UploadOutcome::Detached => return Ok(WriteOutcome::Detached),
            }
        }
    }

    Ok(WriteOutcome::Performed)
}

fn write_verified(snapshot: &PageSnapshot, write: &PlannedWrite, state: &FieldState) -> bool {
    match write {
        PlannedWrite::Text { value, .. } => state.value.as_deref() == Some(value.as_str()),
        PlannedWrite::Select { reference, value } => {
            let Some(selected) = state.selected_text.as_deref() else {
                return false;
            };
            let selected = selected.trim();
            let native = snapshot
                .elements
                .iter()
                .any(|element| element.reference == *reference && element.tag == "select");
            if native {
                selected == value
            } else {
                let wanted = normalize_option(value);
                normalize_option(selected).contains(&wanted)
                    || state
                        .value
                        .as_deref()
                        .is_some_and(|current| normalize_option(current).contains(&wanted))
            }
        }
        PlannedWrite::Check { checked, .. } => state.checked == Some(*checked),
        PlannedWrite::Upload { .. } => state.file_count >= 1,
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}
