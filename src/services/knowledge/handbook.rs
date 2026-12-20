use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::services::ai::{AiClient, AiError};
use crate::services::knowledge::key;

const OUTLINE_PROMPT: &str = include_str!("outline.md");
const LESSON_PROMPT: &str = include_str!("lesson.md");
const MAX_OBJECTIVES: usize = 12;
const MAX_OBJECTIVE_CHARS: usize = 160;
const MAX_EXAMPLES: usize = 3;
const MAX_TEXT_CHARS: usize = 8_000;
const MAX_TITLES: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Content {
    Outline(Outline),
    Lesson(Lesson),
}

impl Content {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Outline(_) => "outline",
            Self::Lesson(_) => "lesson",
        }
    }
}

pub fn checked(content: Content, kind: &str) -> Option<Content> {
    (content.kind() == kind && validate(&content).is_ok()).then_some(content)
}

pub fn parse_stored(raw: &str, kind: &str) -> Option<Content> {
    checked(serde_json::from_str(raw).ok()?, kind)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    pub objectives: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lesson {
    pub explanation: String,
    pub examples: Vec<Example>,
    pub exercise: String,
    pub solution: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Example {
    pub explanation: String,
    pub code: Option<String>,
}

#[derive(Serialize)]
struct PromptData<'a> {
    topic: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    objective: Option<&'a str>,
    titles: Vec<&'a str>,
}

fn prompt_data(topic: &str, objective: Option<&str>, titles: &[String]) -> String {
    let data = PromptData {
        topic,
        objective,
        titles: titles.iter().take(MAX_TITLES).map(String::as_str).collect(),
    };
    serde_json::to_string(&data).expect("handbook prompt data serializes")
}

pub async fn generate(
    client: &AiClient,
    topic: &str,
    objective: Option<&str>,
    titles: &[String],
) -> Result<Content, AiError> {
    let prompt = prompt_data(topic, objective, titles);
    let content = match objective {
        Some(_) => {
            let lesson: Lesson = client.generate_once(LESSON_PROMPT, prompt).await?;
            Content::Lesson(lesson)
        }
        None => {
            let outline: Outline = client.generate_once(OUTLINE_PROMPT, prompt).await?;
            Content::Outline(outline)
        }
    };
    validate(&content)?;
    Ok(content)
}

pub fn validate(content: &Content) -> Result<(), AiError> {
    match content {
        Content::Outline(outline) => validate_outline(outline),
        Content::Lesson(lesson) => validate_lesson(lesson),
    }
}

fn invalid(message: impl Into<String>) -> AiError {
    AiError::InvalidResponse(message.into())
}

fn validate_prose(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("lesson {field} is blank")));
    }
    if value.chars().count() > MAX_TEXT_CHARS {
        return Err(invalid(format!("lesson {field} exceeds {MAX_TEXT_CHARS} characters")));
    }
    Ok(())
}

fn validate_outline(outline: &Outline) -> Result<(), AiError> {
    if outline.objectives.is_empty() || outline.objectives.len() > MAX_OBJECTIVES {
        return Err(invalid(format!(
            "outline must have between 1 and {MAX_OBJECTIVES} objectives"
        )));
    }
    let mut keys = HashSet::with_capacity(outline.objectives.len());
    for objective in &outline.objectives {
        if objective.trim().is_empty() {
            return Err(invalid("outline objective is blank"));
        }
        if objective.chars().count() > MAX_OBJECTIVE_CHARS {
            return Err(invalid(format!(
                "outline objective exceeds {MAX_OBJECTIVE_CHARS} characters"
            )));
        }
        if !keys.insert(key(objective)) {
            return Err(invalid("outline objectives must be distinct"));
        }
    }
    Ok(())
}

fn validate_lesson(lesson: &Lesson) -> Result<(), AiError> {
    if lesson.examples.is_empty() || lesson.examples.len() > MAX_EXAMPLES {
        return Err(invalid(format!(
            "lesson must have between 1 and {MAX_EXAMPLES} examples"
        )));
    }
    validate_prose(&lesson.explanation, "explanation")?;
    validate_prose(&lesson.exercise, "exercise")?;
    validate_prose(&lesson.solution, "solution")?;
    for (index, example) in lesson.examples.iter().enumerate() {
        validate_prose(&example.explanation, &format!("examples[{index}].explanation"))?;
        if let Some(code) = &example.code {
            if code.trim().is_empty() {
                return Err(invalid(format!("lesson examples[{index}].code is blank")));
            }
            if code.chars().count() > MAX_TEXT_CHARS {
                return Err(invalid(format!(
                    "lesson examples[{index}].code exceeds {MAX_TEXT_CHARS} characters"
                )));
            }
        }
    }
    Ok(())
}
