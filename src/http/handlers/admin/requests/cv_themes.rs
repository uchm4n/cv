#[laravel::input]
#[validate(authenticated)]
pub struct UpdateCvTheme {
    #[validate(required, max_length(64))]
    pub key: String,
}
