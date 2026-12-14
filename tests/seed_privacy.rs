#![cfg(not(feature = "standalone"))]

use std::{fs, path::PathBuf};

use app::{
    models::{Cv, CvType},
    seeders,
    support::cvs,
    testing,
};
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn clean_fixture_is_fictional(_app: Application) -> laravel::Result<()> {
    assert_eq!(Cv::query().count().await?, 2);
    assert_eq!(cvs::active().await?.unwrap().full_name, "Alex Example");
    Ok(())
}

fn empty_app() -> Application {
    testing::unseeded().create()
}

#[laravel::test(app = empty_app)]
async fn unseeded_install_has_no_profiles(_app: Application) -> laravel::Result<()> {
    assert!(cvs::active().await?.is_none());
    assert_eq!(Cv::query().count().await?, 0);
    Ok(())
}

fn seed_dir() -> PathBuf {
    std::env::temp_dir().join(format!("cv-seeds-{}", std::process::id()))
}

fn import_app() -> Application {
    testing::unseeded()
        .with_env("CV_SEED_DIR", seed_dir().join("inputs").to_string_lossy())
        .with_env("CV_TYPE", "ai_developer")
        .create()
}

#[laravel::test(app = import_app)]
async fn local_seed_validates_both_files_before_inserting_missing_bases(_app: Application) -> laravel::Result<()> {
    let dir = seed_dir();
    fs::create_dir(&dir).unwrap();
    let dir = dir.join("inputs");
    // A missing optional directory is a clean install.
    seeders::cv().await?;
    assert_eq!(Cv::query().count().await?, 0);

    fs::create_dir(&dir).unwrap();
    let mut profile = json!({
        "full_name": "Alex Example", "role": "Engineer", "location": "Brookhaven",
        "linkedin_url": "https://example.org/profile", "github_url": "https://example.org/code",
        "summary": "", "work_history": [], "skills": [], "projects": [], "education": [], "certificates": []
    });
    let full = dir.join("full_stack_developer.json");
    let ai = dir.join("ai_developer.json");
    fs::write(&full, profile.to_string()).unwrap();
    let mut invalid = profile.clone();
    invalid["skills"] = json!([{"title": "Backend", "items": ["Rust"], "id": 1}]);
    fs::write(&ai, invalid.to_string()).unwrap();
    assert!(seeders::cv().await.is_err());
    assert_eq!(Cv::query().count().await?, 0);
    for key in ["id", "status", "cv_type", "pipeline_id"] {
        let mut invalid = profile.clone();
        invalid[key] = json!(1);
        fs::write(&ai, invalid.to_string()).unwrap();
        assert!(seeders::cv().await.is_err());
        assert_eq!(Cv::query().count().await?, 0);
    }
    profile["role"] = json!("AI Engineer");
    fs::write(&ai, profile.to_string()).unwrap();
    seeders::cv().await?;
    let active = cvs::active().await?.unwrap();
    assert_eq!(active.cv_type, CvType::AiDeveloper);
    let other = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    cvs::activate(&other).await?;
    fs::write(&full, profile.to_string()).unwrap();
    seeders::cv().await?;
    assert_eq!(Cv::query().count().await?, 2);
    assert_eq!(cvs::active().await?.unwrap().role, "Engineer");
    fs::remove_dir_all(seed_dir()).unwrap();
    Ok(())
}
