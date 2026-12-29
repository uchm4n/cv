#[laravel::input]
#[validate(authenticated)]
pub struct CreateScanSource {
    #[validate(required)]
    pub url: String,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateScanSource {
    pub enabled: Option<bool>,
    pub url: Option<String>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateScanSourceName {
    #[validate(max_length(80))]
    pub name: Option<String>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateSourceSettings {
    pub settings: crate::support::scan_sources::SourceGroupSettingsInput,
}

#[laravel::input]
#[validate(authenticated)]
pub struct EvaluatePipelines {
    pub pipeline_ids: Vec<i64>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct CreatePickerSession {
    #[validate(required)]
    pub url: String,
    pub kind: Option<crate::models::SourceKind>,
}

#[laravel::query]
pub struct SourceItemsQuery {
    pub page: Option<u32>,
    pub q: Option<String>,
    pub tab: Option<String>,
}
