use laravel::http::Download;
use laravel::inertia::{self, Page};
use laravel::model::update;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::view::View;
use serde::Serialize;

#[cfg(feature = "standalone")]
use crate::http::handlers::admin::onboarding;
use crate::http::handlers::cv::render;
use crate::http::handlers::requests::update_cv::UpdateCv;
#[cfg(feature = "standalone")]
use crate::models::LocalWorkspace;
use crate::models::OnboardingStep;
use crate::models::{Cv, Pipeline, User};
use crate::services::cv_import::{self, ProfileDraft};
use crate::support::cv_themes;
use crate::support::cvs;

#[laravel::query]
pub struct CvCreateQuery {
    pub draft: Option<String>,
}

#[derive(Serialize)]
pub struct CvSummary {
    pub id: u64,
    pub profile_name: String,
    pub label: String,
    pub full_name: String,
    pub role: String,
    pub active: bool,
    pub pipeline_id: Option<i64>,
    pub updated_at: Timestamp,
    pub work_entries: usize,
    pub skills: usize,
    pub projects: usize,
}

fn label(cv: &Cv) -> String {
    let Some(pipeline) = cv.pipeline.as_ref() else {
        return cv.profile_name.clone();
    };

    let title = payload_field(pipeline, "title");
    let company = payload_field(pipeline, "company");

    match (title, company) {
        (Some(title), Some(company)) => format!("Tailored · {title} at {company}"),
        (Some(title), None) => format!("Tailored · {title}"),
        _ => format!("Tailored CV #{}", cv.id),
    }
}

fn payload_field<'a>(pipeline: &'a Pipeline, key: &str) -> Option<&'a str> {
    pipeline.payload.as_ref()?.get(key)?.as_str()
}

/// Display-only setup checkpoint for entry-point gating: the owner's
/// step in standalone, `None` in hosted (and when there is no owned
/// workspace), so hosted pages render exactly as before.
async fn onboarding_step_for(user_id: u64) -> laravel::Result<Option<OnboardingStep>> {
    #[cfg(feature = "standalone")]
    {
        Ok(match LocalWorkspace::current().await? {
            Some(workspace) if workspace.user_id == user_id => Some(workspace.onboarding_step),
            _ => None,
        })
    }
    #[cfg(not(feature = "standalone"))]
    {
        let _ = user_id;
        Ok(None)
    }
}

pub async fn index(Authenticated(user): Authenticated<User>) -> laravel::Result<Page> {
    let cvs = Cv::query().with(Cv::pipeline).order_by(Cv::id.asc()).get().await?;
    let mut summaries = cvs
        .iter()
        .map(|cv| CvSummary {
            id: cv.id,
            profile_name: cv.profile_name.clone(),
            label: label(cv),
            full_name: cv.full_name.clone(),
            role: cv.role.clone(),
            active: cv.is_active(),
            pipeline_id: cv.pipeline_id,
            updated_at: cv.updated_at,
            work_entries: cv.work_history.0.len(),
            skills: cv.skills.0.iter().map(|group| group.items.len()).sum(),
            projects: cv.projects.0.len(),
        })
        .collect::<Vec<_>>();
    summaries.sort_by_key(|cv| !cv.active);

    let onboarding_step = onboarding_step_for(user.id).await?;

    Ok(inertia::render(
        "admin/Cv/Index",
        inertia::props! {
            cvs => summaries,
            onboarding_step,
            ai_configured => crate::http::handlers::admin::ai_configured(),
        },
    ))
}

pub async fn create(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Query(query): Query<CvCreateQuery>,
) -> laravel::Result<Response> {
    let mut draft: Option<ProfileDraft> = None;

    if let Some(handle) = query.draft.as_deref().filter(|handle| !handle.is_empty()) {
        let staged = cv_import::session_handles(&session)
            .iter()
            .any(|staged| staged == handle)
            .then(|| cv_import::load_draft(user.id, handle))
            .flatten();
        match staged {
            Some(staged) => draft = Some(staged),
            None => {
                cv_import::forget_handle(&session, handle);
                return Ok(Redirect::to("/admin/cv/create")
                    .with("status", "This import preview has expired or is no longer available.")
                    .into_response());
            }
        }
    }

    #[cfg(feature = "standalone")]
    let (wizard_step, wizard_attempt) = match LocalWorkspace::current().await? {
        Some(workspace) if workspace.user_id == user.id && workspace.onboarding_step == OnboardingStep::Profile => (
            Some(workspace.onboarding_step),
            Some(onboarding::ensure_attempt(&session)),
        ),
        _ => (None, None),
    };
    #[cfg(not(feature = "standalone"))]
    let (wizard_step, wizard_attempt): (Option<crate::models::OnboardingStep>, Option<String>) = (None, None);

    let theme = cv_themes::active().await?.key;
    let themes = cv_themes::options().await?;
    Ok(inertia::render(
        "admin/Cv/Edit",
        inertia::props! {
            mode => "create",
            draft,
            cv => Option::<Cv>::None,
            label => Option::<String>::None,
            preview_url => Option::<String>::None,
            pdf_url => Option::<String>::None,
            theme,
            themes,
            wizard_step,
            wizard_attempt,
            from_wizard => wizard_step.is_some(),
            onboarding_step => onboarding_step_for(user.id).await?,
        },
    )
    .into_response())
}

pub async fn store(
    Authenticated(_user): Authenticated<User>,
    session: Session,
    Valid(form): Valid<UpdateCv>,
) -> laravel::Result<Redirect> {
    let _from_wizard = form.from_wizard.unwrap_or(false);
    let _expected_step = form.expected_step;
    let _wizard_attempt = form.wizard_attempt.clone().filter(|attempt| !attempt.is_empty());
    let _branch = form.branch.clone();
    let fields = form.into_create_fields()?;

    // Wizard guard (standalone only): the first profile save while the
    // owner sits at the Profile checkpoint — manual entry and both
    // import branches alike, since imports only stage a draft that
    // saves through here — must carry the live session attempt nonce
    // and the expected checkpoint. The compare-and-set advance and
    // the insert+activation commit or roll back together, so a
    // double-click, back-button replay, or historic form replayed
    // after a reopen cannot create a duplicate. A stale wizard form
    // that presents wizard fields after a profile exists is
    // rejected the same way; ordinary saves (no wizard fields, after
    // the wizard has moved on) never touch wizard state.
    #[cfg(feature = "standalone")]
    if let Some(workspace) = LocalWorkspace::current().await?
        && workspace.user_id == _user.id
    {
        let presents_wizard = _from_wizard || _expected_step.is_some() || _wizard_attempt.is_some();
        let has_base = Cv::query().filter(Cv::pipeline_id.is_null()).exists().await?;
        let guarded_first = !has_base && workspace.onboarding_step == OnboardingStep::Profile;
        if guarded_first || presents_wizard {
            match _branch.as_deref() {
                None | Some("pdf" | "json" | "manual" | "scratch") => {}
                Some(_) => return Err(onboarding::field_error("branch", "Choose a known profile branch.")),
            }
            let nonce_ok =
                _wizard_attempt.is_some() && session.get::<String>(onboarding::ATTEMPT_KEY) == _wizard_attempt;
            if !nonce_ok
                || _expected_step != Some(OnboardingStep::Profile)
                || workspace.onboarding_step != OnboardingStep::Profile
            {
                return Ok(Redirect::to("/admin/onboarding").with(
                    "status",
                    "This setup step was already completed. Refresh to see the current step.",
                ));
            }
            let next = if _branch.as_deref() == Some("pdf") || onboarding::ai_configured() {
                OnboardingStep::Browser
            } else {
                OnboardingStep::Ai
            };
            let owner_id = _user.id;
            laravel::db::transaction(async move |_| {
                if !LocalWorkspace::advance(owner_id, OnboardingStep::Profile, next).await? {
                    return Err(laravel::abort(409));
                }
                cvs::create_base(fields).await
            })
            .await?;
            onboarding::clear_attempt(&session);
            cv_import::clear_session_drafts(&session);

            return Ok(Redirect::to("/admin/onboarding").with("status", "Profile created."));
        }
    }

    let cv = cvs::create_base(fields).await?;
    cv_import::clear_session_drafts(&session);

    Ok(Redirect::to(format!("/admin/cv/{}", cv.id)).with("status", "Profile created."))
}

pub async fn edit(Authenticated(user): Authenticated<User>, cv: Cv) -> laravel::Result<Page> {
    let cv = Cv::query().with(Cv::pipeline).find_or_fail(cv.id).await?;
    let label = label(&cv);
    let preview_url = format!("/admin/cv/{}/preview", cv.id);
    let pdf_url = format!("/admin/cv/{}/pdf", cv.id);
    let onboarding_step = onboarding_step_for(user.id).await?;
    let theme = cv_themes::active().await?.key;
    let themes = cv_themes::options().await?;

    Ok(inertia::render(
        "admin/Cv/Edit",
        inertia::props! {
            mode => "edit",
            draft => Option::<serde_json::Value>::None,
            cv,
            label,
            preview_url,
            pdf_url,
            theme,
            themes,
            onboarding_step,
        },
    ))
}

pub async fn update(cv: Cv, Valid(form): Valid<UpdateCv>) -> laravel::Result<Redirect> {
    let mut cv = cv;
    let id = cv.id;
    let fields = form.into_fields(&cv.profile_name)?;
    update!(cv { ..fields }).await?;

    Ok(Redirect::to(format!("/admin/cv/{id}")).with("status", "CV saved."))
}

pub async fn preview(cv: Cv) -> laravel::Result<View> {
    let pdf_url = format!("/admin/cv/{}/pdf", cv.id);

    render(&cv, false, false, false, &pdf_url).await
}

pub async fn pdf(cv: Cv) -> laravel::Result<Download> {
    crate::http::handlers::cv_pdf::show_for(&cv).await
}

pub async fn activate(cv: Cv) -> laravel::Result<Redirect> {
    let cv = Cv::query().with(Cv::pipeline).find_or_fail(cv.id).await?;
    let label = label(&cv);
    cvs::activate(&cv).await?;

    Ok(Redirect::back().with("status", format!("{label} activated.")))
}

pub async fn destroy(cv: Cv) -> laravel::Result<Redirect> {
    let cv = Cv::query().with(Cv::pipeline).find_or_fail(cv.id).await?;

    if let Some(reason) = cvs::deletion_blocker(&cv).await? {
        return Ok(Redirect::back().with("status", reason));
    }

    let label = label(&cv);
    cv.delete().await?;

    Ok(Redirect::back().with("status", format!("{label} deleted.")))
}
