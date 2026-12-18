use std::collections::BTreeMap;

use laravel::prelude::*;
use serde::Serialize;

use crate::models::{CoverLetter, Cv, FieldMapping, Pipeline, ScanSource, ScanSourceSettings};
use crate::support::apply_runs::{self, ApplyRunCard};
use crate::support::scan_sources::{detail_metadata, matched_tags};

#[derive(Serialize)]
pub struct PipelineDetail {
    #[serde(flatten)]
    pipeline: Pipeline,
    tailored_cv_id: Option<u64>,
    cover_letter_id: Option<u64>,
    document_conflict: bool,
    apply_run: Option<ApplyRunCard>,
    matched_tags: Vec<String>,
    metadata: BTreeMap<String, Vec<String>>,
    metadata_fields: Option<BTreeMap<String, FieldMapping>>,
}

pub async fn show(pipeline: Pipeline) -> laravel::Result<Json<PipelineDetail>> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;
    let tailored = Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await?;
    let tailored_cv_id = tailored.as_ref().map(|cv| cv.id);
    let letter = CoverLetter::query()
        .filter(CoverLetter::pipeline_id.eq(pipeline.id))
        .first()
        .await?;
    let cover_letter_id = letter.as_ref().map(|letter| letter.id);
    let document_conflict = pipeline.scan.as_ref().is_some_and(|scan| {
        tailored.as_ref().is_some_and(|cv| cv.base_cv_id != Some(scan.cv_id))
            || letter.as_ref().is_some_and(|letter| letter.cv_id != scan.cv_id)
    });
    let apply_run = apply_runs::latest_for_pipeline(pipeline.id)
        .await?
        .map(|run| ApplyRunCard::from(&run));

    let tags = match pipeline.source_id {
        Some(source_id) => ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source_id))
            .await?
            .map(|row| row.tags.0)
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let matched_tags = matched_tags(pipeline.payload.as_ref(), &tags);

    let source = match pipeline.source_id {
        Some(source_id) => ScanSource::find(source_id).await?,
        None => None,
    };
    let mapping = source
        .as_ref()
        .and_then(|source| source.mapping.as_ref().map(|mapping| &mapping.0));
    let metadata = detail_metadata(pipeline.payload.as_ref(), mapping);
    let metadata_fields = mapping.map(|mapping| mapping.metadata.clone());

    Ok(Json(PipelineDetail {
        pipeline,
        tailored_cv_id,
        cover_letter_id,
        document_conflict,
        apply_run,
        matched_tags,
        metadata,
        metadata_fields,
    }))
}
