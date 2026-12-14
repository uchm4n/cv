use std::io;

use laravel::db::{Json, seeder};
use laravel::model::create;
use serde::{Deserialize, Serialize};

use crate::config::services::Cv as CvConfig;
use crate::models::{Certificate, Cv, CvType, Education, Project, SkillGroup, WorkExperience};
use crate::support::cvs;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    full_name: String,
    role: String,
    location: String,
    linkedin_url: String,
    github_url: String,
    summary: String,
    work_history: Vec<WorkExperience>,
    skills: Vec<SkillGroup>,
    projects: Vec<Project>,
    education: Vec<Education>,
    certificates: Vec<Certificate>,
}

#[seeder]
pub async fn cv() -> laravel::Result<()> {
    insert_missing(load().await?).await
}

pub(super) async fn load() -> laravel::Result<Vec<(CvType, Profile)>> {
    let config = laravel::config();
    let dir = &config.section::<CvConfig>().seed_dir;
    if dir.is_empty() {
        return Ok(Vec::new());
    }
    let dir = config.app.base_path.join(dir);
    let mut profiles = Vec::new();
    for kind in [CvType::FullStackDeveloper, CvType::AiDeveloper] {
        let filename = format!("{}.json", kind.slug());
        let bytes = match tokio::fs::read(dir.join(&filename)).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(laravel::Error::new(500, e)),
        };
        let invalid = || {
            laravel::Error::new(
                500,
                io::Error::new(io::ErrorKind::InvalidData, format!("Invalid CV seed: {filename}")),
            )
        };
        let profile: Profile = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        // Shared nested model types otherwise silently discard unknown fields.
        if serde_json::to_value(&profile).map_err(|_| invalid())?
            != serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|_| invalid())?
        {
            return Err(invalid());
        }
        profiles.push((kind, profile));
    }
    Ok(profiles)
}

pub(super) async fn insert_missing(profiles: Vec<(CvType, Profile)>) -> laravel::Result<()> {
    for (kind, profile) in profiles {
        Cv::first_or_create(
            Cv::cv_type.eq(kind) & Cv::pipeline_id.is_null(),
            create!(Cv {
                cv_type: kind,
                profile_name: kind.label(),
                full_name: profile.full_name,
                role: profile.role,
                location: profile.location,
                linkedin_url: profile.linkedin_url,
                github_url: profile.github_url,
                summary: profile.summary,
                work_history: Json(profile.work_history),
                skills: Json(profile.skills),
                projects: Json(profile.projects),
                education: Json(profile.education),
                certificates: Json(profile.certificates),
            }),
        )
        .await?;
    }

    let selected = laravel::config().section::<CvConfig>().cv_type;
    if cvs::active().await?.is_none()
        && let Some(base) = cvs::legacy_profile(selected).await?
    {
        cvs::activate(&base).await?;
    }
    Ok(())
}
