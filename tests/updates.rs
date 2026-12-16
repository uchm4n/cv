#![cfg(feature = "standalone")]

use app::standalone::update_download::{allowed_cdn, expected_digest};
use app::standalone::updates::{
    Failure, Release, Target, UpdateState, available_notice, check_with, dismiss, due, load_state, read_bounded,
    release_key, save_state, select, settings_enabled, visible_notice,
};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;

fn release(tag: &str, asset: &str) -> Release {
    serde_json::from_value(json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "html_url": format!("https://github.com/owner/cv-releases/releases/tag/{tag}"),
        "assets": [{ "name": asset, "browser_download_url": "https://evil.example/payload.exe" }],
    }))
    .expect("fixture release")
}

fn release_json(tag: &str, asset: &str) -> serde_json::Value {
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "html_url": format!("https://github.com/owner/cv-releases/releases/tag/{tag}"),
        "assets": [{ "name": asset, "browser_download_url": "https://evil.example/payload.exe" }],
    })
}

#[test]
fn asset_names_match_the_task5_packaging_contract() {
    assert_eq!(Target::MacArm64.asset_name(), "cv-macos-arm64.zip");
    assert_eq!(Target::MacX64.asset_name(), "cv-macos-x64.zip");
    assert_eq!(Target::WindowsX64.asset_name(), "cv-windows-x64.exe");
    assert_eq!(Target::LinuxX64.asset_name(), "cv-linux-x64");
    assert_eq!(Target::LinuxArm64.asset_name(), "cv-linux-arm64");
}

#[test]
fn stable_release_matches_exact_target() {
    let current: semver::Version = "1.9.0".parse().expect("current");
    let target = Target::MacArm64;
    let good = release("v1.10.0", "cv-macos-arm64.zip");
    let selected = select(&current, target, &good).expect("stable newer exact-target release");
    assert_eq!(selected.version, "1.10.0");

    let wrong_arch = release("v1.10.0", "cv-macos-x64.zip");
    assert!(
        select(&current, target, &wrong_arch).is_none(),
        "wrong architecture never selected"
    );

    let mut draft = release("v1.10.0", "cv-macos-arm64.zip");
    draft.draft = true;
    assert!(select(&current, target, &draft).is_none(), "draft skipped");

    let mut pre = release("v1.10.0", "cv-macos-arm64.zip");
    pre.prerelease = true;
    assert!(select(&current, target, &pre).is_none(), "prerelease flag skipped");

    let pre_tag = release("v1.10.0-beta.1", "cv-macos-arm64.zip");
    assert!(select(&current, target, &pre_tag).is_none(), "prerelease tag skipped");

    let older = release("v1.8.0", "cv-macos-arm64.zip");
    assert!(
        select(&current, target, &older).is_none(),
        "older version yields no notice"
    );

    let equal = release("v1.9.0", "cv-macos-arm64.zip");
    assert!(
        select(&current, target, &equal).is_none(),
        "equal version yields no notice"
    );

    for tag in ["1.10.0", "v1.10", "release-1.10.0", "vX.Y.Z", "v1.10.0+local"] {
        let malformed = release(tag, "cv-macos-arm64.zip");
        assert!(select(&current, target, &malformed).is_none(), "malformed tag {tag}");
    }

    let missing = release("v1.10.0", "cv-windows-x64.exe");
    assert!(
        select(&current, Target::LinuxX64, &missing).is_none(),
        "missing artifact yields no notice"
    );
}

#[test]
fn update_links_are_repo_scoped() {
    let current: semver::Version = "1.9.0".parse().expect("current");
    let good = release("v1.10.0", "cv-macos-arm64.zip");
    let selected = select(&current, Target::MacArm64, &good).expect("selected");
    assert_eq!(
        selected.notes_url,
        "https://github.com/owner/cv-releases/releases/tag/v1.10.0"
    );
    assert_eq!(
        selected.download_url,
        "https://github.com/owner/cv-releases/releases/download/v1.10.0/cv-macos-arm64.zip"
    );
    assert!(
        !selected.download_url.contains("evil.example"),
        "injected asset URL never used"
    );
    assert!(
        !selected.notes_url.contains("evil.example"),
        "injected notes URL never used"
    );

    let mut evil_html = release("v1.10.0", "cv-macos-arm64.zip");
    evil_html.html_url = Some("https://evil.example/owner/cv-releases/releases/tag/v1.10.0".to_string());
    assert!(
        select(&current, Target::MacArm64, &evil_html).is_none(),
        "unexpected release URL rejected"
    );

    let mut evil_path = release("v1.10.0", "cv-macos-arm64.zip");
    evil_path.html_url = Some("https://github.com/owner/other-repo/releases/tag/v1.10.0".to_string());
    // A different repository path is still a well-formed GitHub tag URL; the
    // production check pins it to the configured slug. The link builder must
    // at minimum stay on github.com with that exact repository.
    let selected = select(&current, Target::MacArm64, &evil_path).expect("github-scoped");
    assert!(selected.notes_url.starts_with("https://github.com/owner/other-repo/"));
}

#[test]
fn pinned_release_ignores_cached_urls_and_dismissal() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(release_key("1.10.0"), Some([1, 10, 0]));
    assert_eq!(release_key("1.10.0+local"), None);

    let current = "1.9.0".parse()?;
    let mut notice = select(&current, Target::LinuxX64, &release("v1.10.0", "cv-linux-x64")).unwrap();
    notice.notes_url = "https://evil.example/notes".into();
    notice.download_url = "https://evil.example/download".into();
    let config = tempfile::tempdir()?;
    let state = UpdateState {
        notice: Some(notice),
        ..Default::default()
    };
    save_state(config.path(), &state)?;
    dismiss(config.path())?;

    let mut state = load_state(config.path());
    let pinned = available_notice(&state, "owner/cv", &current, Target::LinuxX64).unwrap();
    assert_eq!(
        pinned.download_url,
        "https://github.com/owner/cv/releases/download/v1.10.0/cv-linux-x64"
    );
    assert_eq!(pinned.notes_url, "https://github.com/owner/cv/releases/tag/v1.10.0");
    assert!(visible_notice(&state).is_none());
    assert!(available_notice(&state, "../cv", &current, Target::LinuxX64).is_none());
    for version in ["1.8.0", "1.9.0", "v1.10.0", "1.10.0-beta.1", "1.10.0+local"] {
        state.notice.as_mut().unwrap().version = version.into();
        assert!(
            available_notice(&state, "owner/cv", &current, Target::LinuxX64).is_none(),
            "{version}"
        );
    }
    Ok(())
}

#[test]
fn checksum_and_cdn_are_exact() -> Result<(), Box<dyn std::error::Error>> {
    let sums = format!("{}  cv-linux-x64\n", "ab".repeat(32));
    assert_eq!(expected_digest(sums.as_bytes(), Target::LinuxX64).unwrap(), [0xab; 32]);
    assert!(expected_digest(sums.repeat(2).as_bytes(), Target::LinuxX64).is_err());
    assert!(expected_digest(sums.as_bytes(), Target::LinuxArm64).is_err());

    let other = format!("{}  cv-linux-arm64\n", "01".repeat(32));
    let both = format!("{other}{sums}");
    assert_eq!(expected_digest(both.as_bytes(), Target::LinuxX64)?, [0xab; 32]);
    assert_eq!(expected_digest(both.as_bytes(), Target::LinuxArm64)?, [0x01; 32]);
    for invalid in [
        other.repeat(2),
        other.replace("01", "AB"),
        other.replace("01", "gg"),
        other[1..].to_string(),
        other.replace("  ", " "),
        other.replace("arm64", "x64.bak"),
        "\n".to_string(),
    ] {
        assert_eq!(
            expected_digest(format!("{sums}{invalid}").as_bytes(), Target::LinuxX64),
            Err(Failure::Integrity),
            "{invalid:?}"
        );
    }

    assert!(allowed_cdn(
        &"https://release-assets.githubusercontent.com/a?sig=abc".parse()?
    ));
    assert!(!allowed_cdn(
        &"https://release-assets.githubusercontent.com.example.org/a".parse()?
    ));
    for url in [
        "http://release-assets.githubusercontent.com/a",
        "https://release-assets.githubusercontent.com:8443/a",
        "https://user@release-assets.githubusercontent.com/a",
        "https://:pass@release-assets.githubusercontent.com/a",
        "https://release-assets.githubusercontent.com/a#fragment",
    ] {
        assert!(!allowed_cdn(&url.parse()?), "{url}");
    }
    Ok(())
}

#[test]
fn daily_check_boundaries() {
    assert!(!due(86_399, Some(0), true));
    assert!(due(86_400, Some(0), true));
    assert!(!due(100_000, None, false));
    assert!(due(100_000, None, true));
    assert!(!due(50, Some(100), true), "clock shifted backwards is never due");
}

#[test]
fn dismiss_persists_per_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let notice = |version: &str| app::standalone::updates::UpdateNotice {
        version: version.to_string(),
        notes_url: format!("https://github.com/owner/cv-releases/releases/tag/v{version}"),
        download_url: format!("https://github.com/owner/cv-releases/releases/download/v{version}/cv-macos-arm64.zip"),
    };
    let state = UpdateState {
        notice: Some(notice("1.10.0")),
        ..Default::default()
    };
    save_state(&config, &state).expect("save state");
    assert!(visible_notice(&load_state(&config)).is_some());

    dismiss(&config).expect("dismiss");
    let state = load_state(&config);
    assert_eq!(state.dismissed_version.as_deref(), Some("1.10.0"));
    assert!(visible_notice(&state).is_none(), "dismissed version stays hidden");

    let mut state = state;
    state.notice = Some(notice("1.11.0"));
    assert!(visible_notice(&state).is_some(), "a newer version surfaces again");
}

#[laravel::test]
async fn disabled_background_check_makes_zero_requests(_app: Application) {
    let http = client::fake();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        false,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::Disabled));
    http.assert_nothing_sent();
}

#[laravel::test]
async fn malformed_repository_means_unavailable_without_requests(_app: Application) {
    let http = client::fake();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    for slug in [
        None,
        Some(""),
        Some("noslash"),
        Some("a/b/c"),
        Some("https://evil.example/x"),
        Some("../x"),
    ] {
        let outcome = check_with(&config, slug, true, true, 100_000, &current, Some(Target::MacArm64)).await;
        assert!(
            matches!(outcome, app::standalone::updates::CheckOutcome::Unavailable),
            "slug {slug:?}"
        );
    }
    http.assert_nothing_sent();
}

#[laravel::test]
async fn successful_check_persists_notice_and_rate_limits_the_next_one(_app: Application) {
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        release_json("v1.10.0", "cv-macos-arm64.zip"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    let notice = match outcome {
        app::standalone::updates::CheckOutcome::Checked(Some(notice)) => notice,
        other => panic!("expected a checked notice, got {other:?}"),
    };
    assert_eq!(notice.version, "1.10.0");
    http.assert_sent_count(1);

    let state = load_state(&config);
    assert_eq!(state.last_attempt, Some(100_000));
    assert_eq!(state.last_success, Some(100_000));
    assert_eq!(
        state.notice.as_ref().map(|notice| notice.version.as_str()),
        Some("1.10.0")
    );
    assert!(visible_notice(&state).is_some());

    // Inside 24 h the background check must not request again.
    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000 + 86_399,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::NotDue));
    http.assert_sent_count(1);
}

#[laravel::test]
async fn case_differing_release_slug_still_selects_and_persists_notice(_app: Application) {
    // GitHub owner/repo names are case-insensitive: a payload whose
    // html_url differs from the configured slug only by case must
    // still select and persist a notice.
    let payload = json!({
        "tag_name": "v1.10.0",
        "draft": false,
        "prerelease": false,
        "html_url": "https://github.com/Owner/CV-Releases/releases/tag/v1.10.0",
        "assets": [{ "name": "cv-macos-arm64.zip" }],
    });
    let http = client::fake().with("api.github.com/repos/owner/cv-releases/releases/latest", payload);
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        true,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    let notice = match outcome {
        app::standalone::updates::CheckOutcome::Checked(Some(notice)) => notice,
        other => panic!("expected a checked notice for case-differing slug, got {other:?}"),
    };
    assert_eq!(notice.version, "1.10.0");
    http.assert_sent_count(1);
    let state = load_state(&config);
    assert_eq!(
        state.notice.as_ref().map(|notice| notice.version.as_str()),
        Some("1.10.0")
    );
    assert!(visible_notice(&state).is_some());
}

#[laravel::test]
async fn rate_limit_response_sets_retry_deadline_and_sends_no_notice(_app: Application) {
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        client::response().status(403).header("Retry-After", "3600").body("{}"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(
        matches!(outcome, app::standalone::updates::CheckOutcome::RateLimited),
        "403 rate limit is a silent no-notice outcome, got {outcome:?}"
    );
    http.assert_sent_count(1);

    let state = load_state(&config);
    assert_eq!(state.last_attempt, Some(100_000));
    assert_eq!(state.retry_after, Some(103_600));
    assert!(state.notice.is_none());

    // Even a manual check may not bypass the server retry deadline.
    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        true,
        101_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::RetryAfter));
    http.assert_sent_count(1);
}

#[laravel::test]
async fn offline_failure_never_crashes_and_suppresses_busy_retry(_app: Application) {
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        client::failed_connection(),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "0.1.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::Failed));
    http.assert_sent_count(1);
    assert_eq!(load_state(&config).last_attempt, Some(100_000));

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_100,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::NotDue));
    http.assert_sent_count(1);
}

#[tokio::test]
async fn bounded_read_retains_at_most_cap_plus_one() {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    let chunks = futures::stream::iter([
        Ok::<Vec<u8>, std::io::Error>(vec![7u8; 1000]),
        Ok(vec![8u8; 1000]),
        Ok(vec![9u8; 1000]),
    ]);
    let (body, complete) = read_bounded(chunks, 512, deadline).await;
    assert!(!complete, "oversize stream must not complete");
    assert!(body.len() <= 513, "retained {} bytes exceeds cap + 1", body.len());
    assert_eq!(body.len(), 513);

    let chunks = futures::stream::iter([Ok::<Vec<u8>, std::io::Error>(vec![1u8; 512])]);
    let (body, complete) = read_bounded(chunks, 512, deadline).await;
    assert!(complete);
    assert_eq!(body.len(), 512);

    let chunks = futures::stream::iter([Ok::<Vec<u8>, std::io::Error>(vec![1u8; 513])]);
    let (body, complete) = read_bounded(chunks, 512, deadline).await;
    assert!(!complete, "cap + 1 bytes is already too large");
    assert_eq!(body.len(), 513);
}

#[test]
fn settings_load_errors_fail_closed() {
    use app::standalone::settings::Settings;

    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    assert!(!settings_enabled(&config), "missing settings file disables checks");

    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::write(config.join("settings.json"), b"not json").expect("corrupt settings");
    assert!(!settings_enabled(&config), "corrupt settings disable checks");

    let valid = dir.path().join("valid-config");
    Settings::default().write(&valid, 0).expect("write settings");
    assert!(settings_enabled(&valid), "default settings enable checks");
}

#[laravel::test]
async fn oversize_response_fails_closed_without_notice(_app: Application) {
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        client::response().body("x".repeat(600_000)),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::Failed));
    http.assert_sent_count(1);

    let state = load_state(&config);
    assert_eq!(state.last_attempt, Some(100_000));
    assert_eq!(state.last_success, None);
    assert!(state.notice.is_none(), "oversize body is never parsed into a notice");
}

#[laravel::test]
async fn persist_failure_aborts_before_any_request(_app: Application) {
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        release_json("v1.10.0", "cv-macos-arm64.zip"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    // The config path is a regular file: the state save must fail, and
    // the check must abort before sending anything.
    let config = dir.path().join("config");
    std::fs::write(&config, b"not a directory").expect("file config path");
    let current: semver::Version = "1.9.0".parse().expect("current");

    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        100_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, app::standalone::updates::CheckOutcome::Failed));
    http.assert_nothing_sent();
}
