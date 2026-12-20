pub mod state;
pub mod tools;
pub mod turn;

use aisdk::core::language_model::LanguageModelResponseContentType;
use aisdk::core::{AssistantMessage as AisdkAssistantMessage, Message, Messages, UserMessage};
use laravel::time::Dates;

use crate::models::{AssistantRole, AssistantStatus, Cv};
use crate::support::assistant::{AssistantMessageView, AssistantResult};
use crate::support::pipelines::PipelineCard;
use crate::support::scan_runs::ScanRunCard;

pub const SYSTEM_PROMPT: &str = include_str!("prompts/system.md");

pub fn build_system_prompt(cv: &Cv, base_profiles: &[(u64, String)], recent_results: &str) -> String {
    let now = laravel::now().format("%Y-%m-%d %H:%M UTC");
    let cv_json = serde_json::to_string_pretty(cv).unwrap_or_else(|_| "{}".into());
    let mut prompt = format!("{SYSTEM_PROMPT}\n\nCurrent UTC time: {now}\n\nCANDIDATE CV (JSON):\n{cv_json}");

    prompt.push_str("\n\nBASE CV PROFILES (pass cv_id to start_scan):\n");
    if base_profiles.is_empty() {
        prompt.push_str("- none\n");
    } else {
        for (id, label) in base_profiles {
            prompt.push_str(&format!("- #{id} {label}\n"));
        }
    }

    if !recent_results.is_empty() {
        prompt.push_str("\n\nRECENT RESULTS (IDs are usable in tools):\n");
        prompt.push_str(recent_results);
    }

    prompt
}

pub fn build_history(messages: &[AssistantMessageView], replay_reasoning: bool) -> Messages {
    let mut history = Vec::new();

    for message in messages {
        if message.status != AssistantStatus::Complete {
            continue;
        }

        match message.role {
            AssistantRole::User => history.push(Message::User(UserMessage::new(message.content.clone()))),
            AssistantRole::Assistant => {
                if replay_reasoning
                    && let Some(reasoning) = message
                        .reasoning
                        .as_deref()
                        .map(str::trim)
                        .filter(|reasoning| !reasoning.is_empty())
                {
                    history.push(Message::Assistant(AisdkAssistantMessage::new(
                        LanguageModelResponseContentType::Reasoning {
                            content: reasoning.to_string(),
                            extensions: Default::default(),
                        },
                        None,
                    )));
                }
                history.push(Message::Assistant(AisdkAssistantMessage::new(
                    LanguageModelResponseContentType::Text(message.content.clone()),
                    None,
                )));
            }
        }
    }

    history
}

pub fn build_recent_results(messages: &[AssistantMessageView], limit: usize) -> String {
    let mut lines = Vec::new();

    for message in messages.iter().rev() {
        if message.role != AssistantRole::Assistant || message.status != AssistantStatus::Complete {
            continue;
        }

        for result in &message.results {
            match result {
                AssistantResult::Pipelines { items } => {
                    for item in items {
                        if lines.len() >= limit {
                            break;
                        }

                        lines.push(pipeline_line(item));
                    }
                }
                AssistantResult::Pipeline { item } => {
                    if lines.len() < limit {
                        lines.push(pipeline_line(item));
                    }
                }
                AssistantResult::ScanRun { run } => {
                    if lines.len() < limit {
                        lines.push(scan_run_line(run));
                    }
                }
                AssistantResult::TailoredCv { .. } => {}
                AssistantResult::Error { .. } => {}
            }

            if lines.len() >= limit {
                break;
            }
        }

        if lines.len() >= limit {
            break;
        }
    }

    lines.join("\n")
}

fn pipeline_line(card: &PipelineCard) -> String {
    let title = card.title.as_deref().unwrap_or("Untitled");
    let company = card.company.as_deref().unwrap_or("Unknown");
    let score = card
        .score
        .map(|score| format!("{score:.1}"))
        .unwrap_or_else(|| "n/a".into());
    let decision = card.decision.map(|decision| decision.label()).unwrap_or("unscored");

    format!(
        "pipeline #{} — {} — {} ({}, {})",
        card.pipeline_id, company, title, score, decision
    )
}

fn scan_run_line(run: &ScanRunCard) -> String {
    format!(
        "scan run #{} — {}, {} evaluated",
        run.scan_run_id,
        format!("{:?}", run.status).to_ascii_lowercase(),
        run.counts.evaluated
    )
}
