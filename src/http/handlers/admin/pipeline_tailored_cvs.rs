use laravel::prelude::*;

use crate::actions::cv_tailoring;
use crate::models::Pipeline;

pub async fn store(pipeline: Pipeline) -> laravel::Result<Redirect> {
    match cv_tailoring::tailor(&pipeline).await {
        Ok(cv) => Ok(Redirect::to(format!("/admin/cv/{}", cv.id))
            .with("status", "Tailored CV saved. Review it in the CV editor.")),
        Err(error) => Ok(Redirect::back().with("status", error.to_string())),
    }
}
