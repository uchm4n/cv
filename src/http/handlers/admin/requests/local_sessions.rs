#[laravel::input]
#[validate(anyone)]
pub struct Redeem {
    #[validate(required, max_length(128))]
    pub ticket: String,
}
