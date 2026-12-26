use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::http::handlers::admin::requests::cv_themes::UpdateCvTheme;
use crate::models::{CvTheme, User};

pub async fn update(
    Authenticated(_user): Authenticated<User>,
    Valid(form): Valid<UpdateCvTheme>,
) -> laravel::Result<Redirect> {
    if CvTheme::set_active(&form.key).await?.is_none() {
        let mut errors = InvalidInput::new();
        errors.add("key", "Choose a known theme.");
        return Err(errors.into());
    }

    Ok(Redirect::back().with("status", "Theme applied."))
}
