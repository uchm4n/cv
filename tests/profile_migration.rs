use std::{fs::File, process::Command};

use app::{models::Cv, testing};
use laravel::db::{self, col, values};
use serde_json::json;

// The CLI needs committed rows, so these tests cannot use refresh_database's transaction.
struct Database {
    dir: tempfile::TempDir,
    url: String,
    drop_db: Option<Command>,
}

impl Database {
    fn new(legacy: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut drop_db = None;
        let (url, mut restore, fixture) = if let Some(mut url) = testing::postgres_url() {
            let name = format!(
                "cv_{}_test",
                dir.path().file_name().unwrap().to_string_lossy().to_lowercase()
            );
            let maintenance = format!("--maintenance-db={url}");
            assert!(
                Command::new("createdb")
                    .args([&maintenance, &name])
                    .status()
                    .unwrap()
                    .success()
            );
            let mut drop = Command::new("dropdb");
            drop.args([&maintenance, "--force", &name]);
            drop_db = Some(drop);
            url.set_path(&name);
            let mut restore = Command::new("psql");
            restore
                .args(["-Xq", "-v", "ON_ERROR_STOP=1", url.as_str()])
                .stdout(std::process::Stdio::null());
            (url.to_string(), restore, "postgres")
        } else {
            let path = dir.path().join("legacy.sqlite");
            let mut restore = Command::new("sqlite3");
            restore.arg("-bail").arg(&path);
            (format!("sqlite://{}?mode=rwc", path.display()), restore, "sqlite")
        };
        let db = Self { dir, url, drop_db };
        if legacy {
            let sql = File::open(format!("tests/fixtures/legacy/{fixture}.sql")).unwrap();
            assert!(restore.stdin(sql).status().unwrap().success());
        }
        db
    }

    fn app(&self) -> laravel::Application {
        app::configure()
            .for_testing(self.dir.path())
            .with_env("DATABASE_URL", &self.url)
            .create()
    }

    fn migrate(&self) -> Result<(), String> {
        #[cfg(not(feature = "standalone"))]
        {
            let output = Command::new(env!("CARGO_BIN_EXE_cv-rust"))
                .args(["migrate", "--force"])
                .current_dir(self.dir.path())
                .env_clear()
                .env("APP_ENV", "testing")
                .env("APP_KEY", "01234567890123456789012345678901")
                .env("CV_TYPE", "ai_developer")
                .env("CV_SEED_DIR", "")
                .env("DATABASE_URL", &self.url)
                .output()
                .unwrap();
            if output.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        }
        #[cfg(feature = "standalone")]
        {
            // Standalone builds never boot unmarked (and are SQLite-only):
            // migrate runs as a supervised child with explicit config.
            if !self.url.starts_with("sqlite:") {
                return Err("standalone profile_migration fixture requires sqlite".to_owned());
            }
            let runtime =
                app::standalone::assets::prepare(&self.dir.path().join("data")).map_err(|error| error.to_string())?;
            let config = app::standalone::child::ChildConfig {
                executable: std::path::PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
                runtime,
                config_file: self.dir.path().join("child.json"),
                overrides: vec![
                    ("APP_ENV".to_owned(), "testing".to_owned()),
                    ("APP_KEY".to_owned(), "01234567890123456789012345678901".to_owned()),
                    ("CV_TYPE".to_owned(), "ai_developer".to_owned()),
                    ("CV_SEED_DIR".to_owned(), String::new()),
                    ("DATABASE_URL".to_owned(), self.url.clone()),
                ],
            };
            let mut child =
                app::standalone::child::run_with_stderr("migrate", &["--force"], &config, std::process::Stdio::piped())
                    .map_err(|error| error.to_string())?;
            let mut stderr = child.stderr.take().expect("piped stderr");
            let reader = std::thread::spawn(move || {
                use std::io::Read as _;
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                text
            });
            let status = child.wait().map_err(|error| error.to_string())?;
            let captured = reader.join().unwrap_or_default();
            if status.success() {
                Ok(())
            } else {
                Err(format!("supervised migrate failed: {status}: {captured}"))
            }
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Some(drop) = &mut self.drop_db {
            assert!(drop.status().unwrap().success());
        }
    }
}

async fn cv(kind: &str, pipeline: Option<i64>) -> laravel::Result<u64> {
    let now = laravel::now().timestamp();
    let id = db::table("cvs")
        .insert_get_id(
            values! {
                cv_type: kind, full_name: "Alex Example", role: "Engineer", location: "Example",
                linkedin_url: "", github_url: "", summary: "", work_history: json!([]), skills: json!([]),
                projects: json!([]), education: json!([]), certificates: json!([]), pipeline_id: pipeline,
                status: i16::from(pipeline.is_some()), created_at: now, updated_at: now,
            },
            "id",
        )
        .await?;
    Ok(id as u64)
}

async fn pipeline(url: &str) -> laravel::Result<i64> {
    db::table("pipelines")
        .insert_get_id(values! { url: url, original_url: url, status: "evaluated" }, "id")
        .await
}

#[tokio::test]
async fn profile_backfill_preserves_legacy_links() -> laravel::Result<()> {
    let db = Database::new(true);
    db.app()
        .scope(async || {
            let kind = "full_stack_developer";
            cv(kind, None).await?;
            let original_id = cv(kind, None).await?;
            let job = pipeline("https://example.org/job").await?;
            let child = cv(kind, Some(job)).await?;
            let scan = db::table("scans")
                .insert_get_id(
                    values! {
                        pipeline_id: job, cv_id: original_id, score: 8.0, decision: "apply", archetype: "engineer",
                        confidence: "high", summary: "", evaluation: json!({}), model: "example",
                        evaluated_at: laravel::now().timestamp(),
                    },
                    "id",
                )
                .await?;
            db.migrate().unwrap();
            db.migrate().unwrap();
            let migrated = Cv::find_or_fail(original_id).await?;
            let tailored = Cv::find_or_fail(child).await?;
            assert_eq!(migrated.id, original_id);
            assert_eq!(migrated.profile_name, "Full Stack Developer");
            assert_eq!(tailored.base_cv_id, Some(migrated.id));
            assert_eq!(tailored.profile_name, migrated.profile_name);
            assert_eq!(tailored.pipeline_id, Some(job));
            assert!(tailored.is_active());
            #[derive(db::FromRow)]
            struct SavedScan {
                cv_id: u64,
            }
            let saved_scan = db::table("scans")
                .select(["cv_id"])
                .find::<SavedScan>(scan)
                .await?
                .unwrap();
            assert_eq!(saved_scan.cv_id, migrated.id);
            assert_eq!(app::support::cvs::scan_profile().await?.unwrap().id, original_id);
            assert!(migrated.delete().await.is_err());
            Ok(())
        })
        .await
}

#[tokio::test]
async fn ambiguous_profile_backfill_rolls_back() -> laravel::Result<()> {
    let db = Database::new(true);
    db.app()
        .scope(async || {
            let kind = "ai_developer";
            cv(kind, None).await?;
            cv(kind, None).await?;
            let job = pipeline("https://example.org/job").await?;
            let id = cv(kind, Some(job)).await?;
            let ambiguous_result = db.migrate();
            assert!(ambiguous_result.is_err());
            assert!(ambiguous_result.unwrap_err().contains(&format!("CV {id}")));
            assert!(
                !db::default_connection()?
                    .schema()
                    .has_column("cvs", "profile_name")
                    .await?
            );
            assert_eq!(db::table("cvs").count().await?, 3);
            db::table("cvs").filter(col("pipeline_id").is_null()).delete().await?;
            assert!(db.migrate().is_err());
            let base = cv(kind, None).await?;
            let unknown = cv("unexpected_slug", None).await?;
            let error = db.migrate().unwrap_err();
            assert!(error.contains(&format!("CV {unknown}")) && !error.contains("unexpected_slug"));
            db::table("cvs").filter(col("id").eq(unknown)).delete().await?;
            db.migrate().unwrap();
            let tailored = Cv::find_or_fail(id).await?;
            assert_eq!(tailored.base_cv_id, Some(base));
            assert_eq!(tailored.profile_name, "AI Developer");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn fresh_profile_schema_is_repeatable() -> laravel::Result<()> {
    let db = Database::new(false);
    db.migrate().unwrap();
    db.migrate().unwrap();
    db.app()
        .scope(async || {
            assert!(
                db::default_connection()?
                    .schema()
                    .has_column("cvs", "base_cv_id")
                    .await?
            );
            assert_eq!(Cv::query().count().await?, 0);
            Ok(())
        })
        .await
}
