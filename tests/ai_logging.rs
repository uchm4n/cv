use app::config::services::Ai;
use app::models::CoverLetterContent;
use app::services::ai::{AiClient, AiError};
use support::ai_http::serve_json;

mod support;

// Laravel installs one process-wide logger, so keep this test in its own binary.
#[laravel::test]
async fn ai_http_errors_keep_the_status_without_logging_provider_content() -> laravel::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().to_owned();
    let (base_url, _requests) = serve_json(400, r#"{"error":"private-draft-canary"}"#.into());
    let app = app::testing::configure()
        .with_envs([
            ("AI_PROVIDER", "deepseek"),
            ("AI_MODEL", "deepseek-flash"),
            ("AI_API_KEY", "synthetic-key"),
            ("AI_BASE_URL", &base_url),
            ("AI_REASONING_EFFORT", ""),
            ("LOG_CHANNEL", "daily"),
            ("LOG_DAILY_LEVEL", "error"),
        ])
        .with_config(move |config, _| config.logging.path = path)
        .create();
    let logs = app.init_logging()?;
    let ai = AiClient::new(app.config().section::<Ai>())?;
    let result = ai
        .generate_once::<CoverLetterContent>("Write a letter", "CV".into())
        .await;
    assert!(matches!(result, Err(AiError::ProviderHttp { status: 400, .. })));
    drop(logs);

    let mut text = String::new();
    for file in std::fs::read_dir(dir.path())? {
        text.push_str(&std::fs::read_to_string(file?.path())?);
    }
    assert!(text.contains("400"));
    assert!(!text.contains("private-draft-canary"));
    Ok(())
}
