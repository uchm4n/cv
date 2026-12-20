use laravel::Enum;
use laravel::validation::{Field, RuleError, Sometimes, ValidationRule};
use serde::{Deserialize, Serialize};

use crate::actions::knowledge::Decision;
use crate::services::knowledge::CATEGORIES;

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
    pub chapter: Option<i64>,
    pub cursor: Option<String>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct StoreKnowledgeChapter {
    #[validate(required, one_of(["outline", "lesson"]))]
    pub kind: String,
    pub objective: Sometimes<Option<String>>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateSuggestion {
    #[validate(required, one_of(["accept", "merge", "dismiss"]))]
    pub action: String,
    #[validate(min_value(1))]
    pub target_id: Option<i64>,
    #[validate(required, TopicCategory)]
    pub category: Sometimes<String>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateTopic {
    #[validate(required, TopicCategory)]
    pub category: String,
}

struct TopicCategory;

impl ValidationRule for TopicCategory {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(category) if CATEGORIES.contains(&category) => Ok(()),
            _ => Err(field.reject("Choose a valid category.")),
        }
    }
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
