use std::collections::{HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::services::application::browser::{PageSnapshot, is_consent_element};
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
                "checkbox" | "radio" => match entry.checked {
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

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn normalize_option(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}
