use laravel::Enum;
use laravel::validation::Sometimes;
use serde::{Deserialize, Serialize};

use crate::actions::knowledge::Decision;
use crate::services::knowledge::handbook::{Example, Lesson};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeScope {
    #[default]
    Demand,
    All,
}

#[laravel::query]
pub struct KnowledgeQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub company: Option<String>,
    pub role: Option<String>,
    #[default]
    pub scope: KnowledgeScope,
    #[default = 1]
    #[validate(min_value(1))]
    pub page: u32,
    #[default = 1]
    #[validate(min_value(1))]
    pub dispute_page: u32,
    #[default = 1]
    #[validate(min_value(1))]
    pub title_page: u32,
    pub chapter: Option<i64>,
    pub cursor: Option<String>,
}

#[laravel::query]
pub struct SettingsQuery {
    pub section: Option<String>,
    pub q: Option<String>,
    #[default = 1]
    #[validate(min_value(1))]
    pub page: u32,
    pub topic_id: Option<i64>,
    pub chapter_id: Option<i64>,
    pub objective: Option<String>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct SaveCategory {
    #[validate(required)]
    pub name: String,
    #[serde(default)]
    pub make_fallback: bool,
    pub revision: i64,
}

#[laravel::input]
#[validate(authenticated)]
pub struct DeleteCategoryInput {
    pub destination_id: Option<i64>,
    pub revision: i64,
    #[serde(default)]
    pub confirmed: bool,
}

fn keep_old_name_default() -> bool {
    true
}

#[laravel::input]
#[validate(authenticated)]
pub struct SaveSubject {
    pub name: String,
    pub category_id: i64,
    #[serde(default)]
    pub aliases: Vec<Option<String>>,
    #[serde(default = "keep_old_name_default")]
    pub keep_old_name: bool,
    #[serde(default)]
    pub recognize_versions: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub require_review: bool,
    pub revision: i64,
}

#[laravel::input]
#[validate(authenticated)]
pub struct ArchiveRevisionInput {
    pub revision: i64,
}

#[laravel::input]
pub struct ArchiveImpactInput {
    pub aliases: u64,
    pub links: u64,
    pub relations: u64,
    pub resources: u64,
    pub outlines: u64,
    pub lessons: u64,
}

#[laravel::input]
#[validate(authenticated)]
pub struct PurgeArchiveInput {
    pub revision: i64,
    #[serde(default)]
    pub confirmed: bool,
    pub impact: ArchiveImpactInput,
}

#[laravel::input]
#[validate(authenticated)]
pub struct ReclaimSuggestion {
    pub target_id: Option<i64>,
    pub revision: i64,
}

#[laravel::input]
#[validate(authenticated)]
pub struct StoreKnowledgeChapter {
    #[validate(required, one_of(["outline", "lesson"]))]
    pub kind: String,
    pub objective: Sometimes<Option<String>>,
}

#[derive(Clone, Debug)]
#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct SaveLesson {
    pub topic_id: i64,
    pub title: String,
    pub objective: Sometimes<Option<String>>,
    pub revision: Option<i64>,
    pub vault_lesson: LessonInput,
}

#[derive(Clone, Debug)]
#[laravel::input]
#[serde(deny_unknown_fields)]
pub struct LessonInput {
    pub explanation: String,
    pub examples: Vec<ExampleInput>,
    pub exercise: String,
    pub solution: String,
}

#[derive(Clone, Debug)]
#[laravel::input]
#[serde(deny_unknown_fields)]
pub struct ExampleInput {
    pub explanation: String,
    pub code: Option<String>,
}

impl From<LessonInput> for Lesson {
    fn from(input: LessonInput) -> Self {
        Self {
            explanation: input.explanation,
            examples: input
                .examples
                .into_iter()
                .map(|example| Example {
                    explanation: example.explanation,
                    code: example.code,
                })
                .collect(),
            exercise: input.exercise,
            solution: input.solution,
        }
    }
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateSuggestion {
    #[validate(required, one_of(["accept", "merge", "dismiss"]))]
    pub action: String,
    #[validate(min_value(1))]
    pub target_id: Option<i64>,
    #[validate(required)]
    pub category: Sometimes<String>,
}

#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct ClearSuggestions {
    #[validate(accepted)]
    pub confirmed: bool,
    #[validate(required, regex(r"\A[0-9a-f]{16}\z"))]
    pub snapshot: String,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateTopic {
    #[validate(required)]
    pub category: String,
}

#[laravel::input]
#[validate(authenticated)]
pub struct ResolveKnowledgeMatch {
    #[validate(required, min_value(1))]
    pub extraction_id: i64,
    pub decision: Decision,
}

#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct IndexSavedJobs {}

#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct StartKnowledgeReindex {
    pub revision: i64,
}

#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct AdvanceKnowledgeReindex {
    pub after_id: i64,
}
