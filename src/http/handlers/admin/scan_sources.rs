use laravel::http::File;
use laravel::inertia::{self, Page};
use laravel::model::update;
use laravel::prelude::*;
use laravel::validation::invalid;

use crate::actions::scan_sources::{self, CreateSourceError, DispatchCounts, dispatch_evaluations};
use serde::Deserialize;

use crate::http::handlers::admin::requests::scan_sources::{
    CreateScanSource, EvaluatePipelines, SourceItemsQuery, UpdateScanSource, UpdateSourceSettings,
};
use crate::jobs::FetchScanSource;
use crate::models::{MappingField, Pipeline, PipelineStatus, ScanSource, SourceMapping, User};

#[derive(Deserialize, laravel::validation::Validate)]
pub struct SavePickedMapping {
    pub mapping: serde_json::Value,
    pub session_id: Option<String>,
}
use crate::support::pipelines::host_of;
use crate::support::scan_sources::{ItemsPage, SourceGroupSettings, cards_for_user, items_page};

fn owned(source: &ScanSource, user: &User) -> laravel::Result<()> {
    if source.user_id != user.id {
        return Err(laravel::abort(404));
    }

    Ok(())
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<Page> {
    let sources = cards_for_user(user.id).await?;
    #[cfg(feature = "standalone")]
    let onboarding_step = match crate::models::LocalWorkspace::current().await? {
        Some(workspace) if workspace.user_id == user.id => Some(workspace.onboarding_step),
        _ => None,
    };
    #[cfg(not(feature = "standalone"))]
    let onboarding_step: Option<crate::models::OnboardingStep> = None;

    Ok(inertia::render(
        "admin/ScheduledScans",
        inertia::props! {
            sources,
            onboarding_step,
            ai_configured => crate::http::handlers::admin::ai_configured(),
        },
    ))
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<CreateScanSource>,
) -> laravel::Result<Redirect> {
    match scan_sources::create_source(&user, &form.url).await {
        Ok(_) => Ok(Redirect::back()),
        Err(CreateSourceError::InvalidUrl(message)) => {
            invalid!(url => message)
        }
        Err(CreateSourceError::Duplicate) => {
            invalid!(url => "You already track this URL.")
        }
        Err(CreateSourceError::Framework(error)) => Err(error),
    }
}

pub async fn destroy(scan_source: ScanSource, Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    owned(&scan_source, &user)?;

    scan_source.delete().await?;

    Ok(Redirect::back())
}

pub async fn toggle(
    mut scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateScanSource>,
) -> laravel::Result<Redirect> {
    owned(&scan_source, &user)?;

    if let Some(raw_url) = &form.url {
        return match scan_sources::update_source_url(&user, &mut scan_source, raw_url).await {
            Ok(()) => Ok(Redirect::back().status(303)),
            Err(CreateSourceError::InvalidUrl(message)) => {
                invalid!(url => message)
            }
            Err(CreateSourceError::Duplicate) => {
                invalid!(url => "You already track this URL.")
            }
            Err(CreateSourceError::Framework(error)) => Err(error),
        };
    }

    if let Some(enabled) = form.enabled {
        update!(scan_source { enabled }).await?;
    }

    Ok(Redirect::back().status(303))
}

pub async fn update_settings(
    scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<UpdateSourceSettings>,
) -> laravel::Result<Json<SourceGroupSettings>> {
    owned(&scan_source, &user)?;

    Ok(Json(
        scan_sources::save_source_settings(&scan_source, &form.settings).await?,
    ))
}

pub async fn reset_settings(
    scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
) -> laravel::Result<Json<SourceGroupSettings>> {
    owned(&scan_source, &user)?;

    Ok(Json(scan_sources::reset_source_settings(&scan_source).await?))
}

pub async fn refresh(scan_source: ScanSource, Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    owned(&scan_source, &user)?;

    match (FetchScanSource {
        scan_source_id: scan_source.id,
        force_favicon: true,
        scheduled: false,
        ai_revision: crate::services::job_scan::ai::current_ai_pin(),
    })
    .dispatch()
    .await
    {
        Ok(_) => Ok(Redirect::back()),
        Err(_) => Ok(Redirect::back().with(
            "status",
            "Could not queue the fetch. Check the queue connection and worker logs.",
        )),
    }
}

pub async fn save_mapping(
    mut scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
    Json(form): Json<SavePickedMapping>,
) -> laravel::Result<Json<serde_json::Value>> {
    owned(&scan_source, &user)?;

    let mapping: SourceMapping = match serde_json::from_value(form.mapping) {
        Ok(mapping) => mapping,
        Err(error) => return Err(laravel::abort_with(422, format!("invalid mapping: {error}"))),
    };
    if mapping.list.trim().is_empty() || !mapping.fields.contains_key(&MappingField::Url) {
        return Err(laravel::abort_with(422, "Pick a list item and a URL field first."));
    }

    // Replay against the picker snapshot before storing: a mapping that yields
    // no candidates would gather nothing, so reject it while the user can fix it.
    if let Some(session_id) = &form.session_id
        && let Some(preview) = crate::support::picker::preview_mapping(session_id, &mapping)
        && preview.count == 0
    {
        return Err(laravel::abort_with(
            422,
            "No items match this mapping — check the list and URL picks.",
        ));
    }

    let used_browser = form
        .session_id
        .as_deref()
        .is_some_and(crate::support::picker::session_used_browser);
    scan_sources::save_picked_mapping(&mut scan_source, mapping, used_browser).await?;

    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn items(
    scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
    Query(query): Query<SourceItemsQuery>,
) -> laravel::Result<Json<ItemsPage>> {
    owned(&scan_source, &user)?;

    let page = query.page.unwrap_or(1).max(1) as usize;
    let q = query.q.unwrap_or_default();
    let tab = query.tab.unwrap_or_default();

    Ok(Json(items_page(&scan_source, page, &q, &tab).await?))
}

pub async fn evaluate(
    Authenticated(user): Authenticated<User>,
    Valid(form): Valid<EvaluatePipelines>,
) -> laravel::Result<Json<DispatchCounts>> {
    let mut failed = 0;
    let mut dispatchable = Vec::new();

    for pipeline_id in form.pipeline_ids {
        let Some(pipeline) = Pipeline::find(pipeline_id).await? else {
            failed += 1;
            continue;
        };
        let Some(source_id) = pipeline.source_id else {
            failed += 1;
            continue;
        };
        if pipeline.status != PipelineStatus::Fetched {
            failed += 1;
            continue;
        }
        match ScanSource::find(source_id).await? {
            Some(source) if source.user_id == user.id => dispatchable.push(pipeline),
            _ => failed += 1,
        }
    }

    let mut counts = dispatch_evaluations(dispatchable).await?;
    counts.failed += failed;

    Ok(Json(counts))
}

pub async fn evaluate_all(
    scan_source: ScanSource,
    Authenticated(user): Authenticated<User>,
) -> laravel::Result<Json<DispatchCounts>> {
    owned(&scan_source, &user)?;

    let rows = Pipeline::query()
        .filter(Pipeline::source_id.eq(scan_source.id))
        .filter(Pipeline::status.eq(PipelineStatus::Fetched))
        .get()
        .await?;

    Ok(Json(dispatch_evaluations(rows).await?))
}

pub async fn favicon(scan_source: ScanSource, Authenticated(user): Authenticated<User>) -> laravel::Result<Response> {
    owned(&scan_source, &user)?;

    if let Some(path) =
        crate::config::services::stored_favicon_path(scan_source.favicon_path.as_deref().unwrap_or_default())
            .filter(|resolved| resolved.is_file())
    {
        let mut file = File::new(path);
        if let Some(content_type) = &scan_source.favicon_type {
            file = file.content_type(content_type.clone());
        }

        return Ok(file
            .with_header("cache-control", "public, max-age=31536000, immutable")
            .into_response());
    }

    let domain = host_of(&scan_source.url);
    let letter = domain
        .chars()
        .find(|c| c.is_alphabetic())
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('?');
    let hue = domain.bytes().fold(0u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193) % 360
    });
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\"><rect width=\"64\" height=\"64\" fill=\"hsl({hue},45%,45%)\"/><text x=\"32\" y=\"43\" font-family=\"sans-serif\" font-size=\"32\" fill=\"#ffffff\" text-anchor=\"middle\">{letter}</text></svg>"
    );

    Ok(svg
        .into_response()
        .with_header("content-type", "image/svg+xml")
        .with_header("cache-control", "public, max-age=86400"))
}
