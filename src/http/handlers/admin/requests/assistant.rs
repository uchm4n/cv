use laravel::time::Timestamp;

#[laravel::query]
pub struct AssistantHistoryQuery {
    pub before: Option<i64>,
    pub from: Timestamp,
    pub to: Timestamp,
}

#[laravel::input]
#[validate(authenticated)]
pub struct SendAssistantMessage {
    #[validate(required, max_length(4000))]
    pub message: String,
}
