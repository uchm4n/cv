use laravel::Enum;
use laravel::time::{Timestamp, civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};

use crate::models::{Pipeline, PipelineStatus};
use crate::support::pipelines::PipelineCard;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum ScanView {
    #[default]
    Day,
    Week,
    Month,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScanMap {
    pub view: ScanView,
    pub date: String,
    pub date_provided: bool,
    pub from: Timestamp,
    pub to: Timestamp,
    pub entries: Vec<PipelineCard>,
}

pub fn utc_day_range(date: Date) -> laravel::Result<(Timestamp, Timestamp)> {
    let from = date.to_zoned_datetime(TimeZone::UTC)?.timestamp();
    let to = date.tomorrow()?.to_zoned_datetime(TimeZone::UTC)?.timestamp();

    Ok((from, to))
}

pub async fn load(from: Timestamp, to: Timestamp) -> laravel::Result<Vec<PipelineCard>> {
    let pipelines = Pipeline::query()
        .with(Pipeline::scan)
        .filter(!(Pipeline::source_id.is_not_null() & Pipeline::status.eq(PipelineStatus::Fetched)))
        .filter(Pipeline::updated_at.ge(from) & Pipeline::updated_at.lt(to))
        .order_by(Pipeline::updated_at.asc())
        .get()
        .await?;

    Ok(pipelines
        .iter()
        .map(|pipeline| PipelineCard::from_pipeline(pipeline, pipeline.scan.as_ref()))
        .collect())
}
