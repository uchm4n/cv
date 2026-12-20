use crate::actions::knowledge::Decision;

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateSuggestion {
    #[validate(required, one_of(["accept", "merge", "dismiss"]))]
    pub action: String,
    #[validate(min_value(1))]
    pub target_id: Option<i64>,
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
