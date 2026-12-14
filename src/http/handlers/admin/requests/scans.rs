use crate::models::CvType;

#[laravel::input]
#[validate(authenticated)]
pub struct StartScan {
    #[validate(required)]
    pub urls: String,
    #[validate(min_value(1))]
    pub cv_id: Option<u64>,
    pub cv_type: Option<CvType>,
    pub force: Option<bool>,
    #[validate(min_value(1), max_value(100))]
    pub max_jobs: Option<u32>,
}
