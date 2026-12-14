use crate::models::OnboardingStep;

/// One wizard checkpoint transition. `expected_step` is the checkpoint
/// the client last saw; the server compares it in the same write (see
/// `LocalWorkspace::advance`) and derives the target from `action` —
/// the client never names the next step directly. `branch` is a
/// transient hint (`pdf`, `json`, `manual`, `scratch`), never persisted.
#[laravel::input]
#[validate(authenticated)]
pub struct UpdateOnboarding {
    #[validate(required)]
    pub expected_step: OnboardingStep,
    #[validate(required, max_length(32))]
    pub action: String,
    #[validate(max_length(32))]
    pub branch: Option<String>,
}
