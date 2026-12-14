use schemars::JsonSchema;
use serde::Deserialize;

use crate::models::{Cv, Pipeline, Scan, SkillGroup, WorkExperience};
use crate::services::job_scan::ai::{AiClient, AiError};
use crate::support::rich_text::sanitize_rich_text;

pub const HARD_RULES: &str = include_str!("prompts/hard_rules.md");
pub const SYSTEM_PROMPT: &str = include_str!("prompts/tailor.md");

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct TailoredDraft {
    pub role: String,
    pub summary: String,
    pub work_history: Vec<TailoredWorkHistory>,
    pub skills: Vec<SkillGroup>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct TailoredWorkHistory {
    pub bullets: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TailoredContent {
    pub role: String,
    pub summary: String,
    pub work_history: Vec<WorkExperience>,
    pub skills: Vec<SkillGroup>,
}

pub fn system_prompt() -> String {
    format!("{}\n\n{}", HARD_RULES.trim(), SYSTEM_PROMPT.trim())
}

pub fn user_prompt(cv: &Cv, pipeline: &Pipeline, scan: &Scan) -> String {
    let cv_json = serde_json::to_string_pretty(cv).unwrap_or_else(|_| "{}".into());
    let job_json = crate::support::pipelines::prompt_json(pipeline);
    let evaluation_json = serde_json::to_string_pretty(&scan.evaluation.0).unwrap_or_else(|_| "{}".into());

    format!("CANDIDATE CV (JSON):\n{cv_json}\n\nJOB (JSON):\n{job_json}\n\nEVALUATION (JSON):\n{evaluation_json}")
}

pub async fn generate(ai: &AiClient, cv: &Cv, pipeline: &Pipeline, scan: &Scan) -> Result<TailoredDraft, AiError> {
    ai.generate(&system_prompt(), user_prompt(cv, pipeline, scan)).await
}

pub fn apply_draft(cv: &Cv, draft: &TailoredDraft) -> TailoredContent {
    let role = sanitize_rich_text(draft.role.trim());
    let role = if role.trim().is_empty() { cv.role.clone() } else { role };

    let summary = sanitize_rich_text(&draft.summary);
    let summary = if summary.trim().is_empty() {
        cv.summary.clone()
    } else {
        summary
    };

    let work_history = cv
        .work_history
        .0
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut bullets = Vec::new();

            if let Some(draft_entry) = draft.work_history.get(index) {
                for &bullet_index in &draft_entry.bullets {
                    if let Some(bullet) = entry.bullets.get(bullet_index)
                        && !bullets.contains(bullet)
                    {
                        bullets.push(bullet.clone());
                    }
                }
            }

            if bullets.is_empty() {
                bullets = entry.bullets.clone();
            }

            WorkExperience {
                bullets,
                ..entry.clone()
            }
        })
        .collect();

    let mut skills = Vec::new();

    for draft_group in &draft.skills {
        let Some(base_group) = cv
            .skills
            .0
            .iter()
            .find(|group| group.title.trim().eq_ignore_ascii_case(draft_group.title.trim()))
        else {
            continue;
        };

        if skills.iter().any(|group: &SkillGroup| group.title == base_group.title) {
            continue;
        }

        let mut items = Vec::new();

        for item in &draft_group.items {
            if let Some(original) = base_group
                .items
                .iter()
                .find(|base_item| base_item.trim().eq_ignore_ascii_case(item.trim()))
                && !items.contains(original)
            {
                items.push(original.clone());
            }
        }

        for item in &base_group.items {
            if !items.contains(item) {
                items.push(item.clone());
            }
        }

        skills.push(SkillGroup {
            title: base_group.title.clone(),
            items,
        });
    }

    for base_group in &cv.skills.0 {
        if !skills.iter().any(|group| group.title == base_group.title) {
            skills.push(base_group.clone());
        }
    }

    TailoredContent {
        role,
        summary,
        work_history,
        skills,
    }
}
