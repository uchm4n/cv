#![cfg(feature = "standalone")]

use std::fs;
use std::io::{Cursor, Write};

use app::standalone::update_download::{allowed_cdn, expected_digest, install_unit, prepare, stage_dir, verify_staged};
use app::standalone::updates::{
    CheckOutcome, Failure, Phase, Release, Stage, Target, UPDATES_FILE, UpdateState, available_notice, check_with,
    dismiss_key, due, load_state, read_bounded, release_key, save_state, select, settings_enabled, visible_notice,
};
use laravel::http::client;
use laravel::testing::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha256};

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
    dismiss_key(config.path(), release_key("1.10.0").expect("release key"))?;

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

const ID: &str = "0123456789abcdef0123456789abcdef";
const DOWNLOAD: &str = "https://github.com/owner/cv/releases/download/v1.10.0";
const CDN: &str = "https://release-assets.githubusercontent.com/a?sig=abc";
const MAC_EXE: &str = "CV.app/Contents/MacOS/cv-rust";
const MAC_FILES: [&str; 5] = [
    MAC_EXE,
    "CV.app/Contents/Info.plist",
    "CV.app/Contents/Resources/CV.icns",
    "CV.app/Contents/Resources/LICENSE.md",
    "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
];
const SIGNATURE: &str = "CV.app/Contents/_CodeSignature/CodeResources";

fn mac_zip(names: &[&str]) -> laravel::Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &name in names {
        let mode = if name == MAC_EXE { 0o755 } else { 0o644 };
        zip.start_file(name, zip::write::SimpleFileOptions::default().unix_permissions(mode))?;
        zip.write_all(name.as_bytes())?;
    }
    let mut bytes = zip.finish()?.into_inner();
    // package.py writes permissions without Unix file type bits.
    for i in 0..bytes.len() - 4 {
        if &bytes[i..i + 4] == b"PK\x01\x02" {
            bytes[i + 41] &= 0x0f;
        }
    }
    Ok(bytes)
}

fn fake_download(name: &str, expected: &[u8], response: impl Into<client::FakeHandler>) -> client::HttpFake {
    client::fake()
        .with(
            &format!("{DOWNLOAD}/SHA256SUMS"),
            format!("{:x}  {name}\n", Sha256::digest(expected)),
        )
        .with(&format!("{DOWNLOAD}/{name}"), response)
        .prevent_stray_requests()
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().unwrap().permissions().mode() & 0o7777
}

#[laravel::test]
async fn stages_only_matching_asset(_app: Application) -> laravel::Result<()> {
    let original = b"installed";
    for (target, name, executable) in [
        (Target::WindowsX64, "cv-windows-x64.exe", "renamed CV.exe"),
        (Target::LinuxX64, "cv-linux-x64", "my-cv"),
        (Target::LinuxArm64, "cv-linux-arm64", "my cv"),
        (Target::MacArm64, "cv-macos-arm64.zip", MAC_EXE),
        (Target::MacX64, "cv-macos-x64.zip", MAC_EXE),
    ] {
        let root = tempfile::tempdir()?;
        let parent = root.path().canonicalize()?.join("CV test #1");
        let exe = parent.join(executable);
        fs::create_dir_all(exe.parent().unwrap())?;
        fs::write(&exe, original)?;
        #[cfg(unix)]
        let parent_mode = mode(&parent);
        let mac = executable == MAC_EXE;
        let payload = if mac {
            let mut names = MAC_FILES.to_vec();
            if target == Target::MacArm64 {
                names.push(SIGNATURE);
            }
            mac_zip(&names)?
        } else {
            b"new\nprogram\nbytes".to_vec()
        };
        let http = fake_download(name, &payload, client::response().body(payload.clone()));
        let dir = stage_dir(&exe, target, ID)?;
        assert_eq!(dir, parent.join(format!(".cv-update-{ID}")));
        assert!(!dir.exists());
        assert_eq!(
            install_unit(&exe, target)?,
            if mac { parent.join("CV.app") } else { exe.clone() }
        );

        let mut last_progress = (0, None);
        let stage = prepare(&exe, "owner/cv", target, "1.10.0", ID, |received, total| {
            last_progress = (received, total);
            Ok(())
        })
        .await?;
        http.assert_sent_count(2);
        assert_eq!(http.sent()[0].url(), format!("{DOWNLOAD}/SHA256SUMS"));
        assert_eq!(http.sent()[1].url(), format!("{DOWNLOAD}/{name}"));
        assert_eq!(stage.id, ID);
        assert_eq!(stage.version, "1.10.0");
        assert_eq!(stage.asset, name);
        assert_eq!(stage.sha256, <[u8; 32]>::from(Sha256::digest(&payload)));
        assert_eq!(last_progress, (payload.len() as u64, None));
        assert_eq!(fs::read(&exe)?, original);
        assert!(!dir.join("asset.part").exists());
        assert_eq!(fs::read(dir.join("asset"))?, payload);
        #[cfg(unix)]
        {
            assert_eq!(mode(&parent), parent_mode);
            assert_eq!(mode(&dir), 0o700);
        }
        if mac {
            assert_eq!(verify_staged(&exe, target, &stage)?, dir.join("CV.app"));
            for file in MAC_FILES {
                assert_eq!(fs::read(dir.join(file))?, file.as_bytes());
                #[cfg(unix)]
                assert_eq!(mode(&dir.join(file)), if file == MAC_EXE { 0o755 } else { 0o644 });
            }
            assert_eq!(dir.join(SIGNATURE).exists(), target == Target::MacArm64);
        } else {
            assert_eq!(fs::read(verify_staged(&exe, target, &stage)?)?, payload);
            #[cfg(unix)]
            if target != Target::WindowsX64 {
                assert_eq!(mode(&dir.join("asset")), 0o755);
            }
        }
        if target == Target::LinuxArm64 {
            assert!(verify_staged(&exe, Target::LinuxX64, &stage).is_err());
        }
        fs::write(dir.join("asset"), b"changed")?;
        assert!(verify_staged(&exe, target, &stage).is_err());
    }
    Ok(())
}

#[laravel::test]
async fn broken_stream_never_ready(_app: Application) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let exe = root.path().join("CV test #1");
    fs::write(&exe, b"original")?;
    let target = Target::LinuxX64;
    let partial = stage_dir(&exe, target, ID)?;
    let download = || prepare(&exe, "owner/cv", target, "1.10.0", ID, |_, _| Ok(()));
    let redirect = |url: &str| client::response().status(302).header("Location", url);
    for response in [
        client::response().header("Content-Length", "7").body("target"),
        client::response().header("Content-Length", "5").body("target"),
        client::response().header("Content-Length", "invalid").body("target"),
        client::response().header("Content-Length", "+6").body("target"),
        client::response().header("Content-Length", "536870913").body("target"),
        client::response().status(206).body("target"),
        redirect("http://release-assets.githubusercontent.com/a"),
    ] {
        let http = fake_download("cv-linux-x64", b"target", response);
        let failed = download().await;
        assert!(failed.is_err() && !partial.exists());
        http.assert_sent_count(2);
    }
    {
        let _http = fake_download("cv-linux-x64", b"target", "tar");
        let wrong_hash = download().await;
        assert!(matches!(wrong_hash, Err(Failure::Integrity)));
        assert!(!partial.exists());
    }
    {
        let http = client::fake().with("SHA256SUMS", "a".repeat(65537));
        assert!(download().await.is_err() && !partial.exists());
        http.assert_sent_count(1);
    }
    {
        let http = fake_download("cv-linux-x64", b"target", redirect(CDN)).with(CDN, redirect(CDN));
        assert!(download().await.is_err() && !partial.exists());
        http.assert_sent_count(3);
    }
    {
        let _http = fake_download("cv-linux-x64", b"target", "target");
        let failed = prepare(&exe, "owner/cv", target, "1.10.0", ID, |_, _| Err(Failure::Location)).await;
        assert!(matches!(failed, Err(Failure::Location)) && !partial.exists());
    }
    let http = fake_download("cv-linux-x64", b"target", redirect(CDN))
        .with(CDN, client::response().header("Content-Length", "6").body("target"));
    let mut progress = Vec::new();
    let stage = prepare(&exe, "owner/cv", target, "1.10.0", ID, |bytes, total| {
        progress.push((bytes, total));
        Ok(())
    })
    .await?;
    http.assert_sent_count(3);
    assert_eq!(http.sent()[2].url(), CDN);
    assert_eq!(progress, [(6, Some(6))]);
    assert_eq!(download().await, Err(Failure::Location));
    assert_eq!(fs::read(verify_staged(&exe, target, &stage)?)?, b"target");
    assert_eq!(fs::read(&exe)?, b"original");
    Ok(())
}

#[cfg(unix)]
#[laravel::test]
async fn download_never_writes_through_a_replaced_stage(_app: Application) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let exe = root.path().join("cv");
    fs::write(&exe, b"original")?;
    let stage = stage_dir(&exe, Target::LinuxX64, ID)?;
    let other = root.path().join("other");
    fs::create_dir(&other)?;
    let sentinel = other.join("asset");
    fs::write(&sentinel, b"unrelated")?;
    let _http = fake_download("cv-linux-x64", b"target", move |_: &client::Request| {
        fs::remove_dir(&stage).unwrap();
        std::os::unix::fs::symlink(&other, &stage).unwrap();
        "target"
    });
    let result = prepare(&exe, "owner/cv", Target::LinuxX64, "1.10.0", ID, |_, _| Ok(())).await;
    assert_eq!(fs::read(&sentinel)?, b"unrelated");
    assert_eq!(result, Err(Failure::Location));
    Ok(())
}

#[laravel::test]
async fn staging_rejects_untrusted_paths_and_releases(_app: Application) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let exe = root.path().join("renamed");
    let target = Target::LinuxX64;
    let http = client::fake();
    assert!(install_unit(&exe, target).is_err());
    assert!(install_unit(root.path(), target).is_err());
    fs::write(&exe, b"original")?;
    assert!(install_unit(&exe, Target::MacX64).is_err());
    for id in ["../other", &ID[..31], &ID.to_uppercase(), &format!("{ID}0")] {
        assert_eq!(stage_dir(&exe, target, id), Err(Failure::Location));
    }
    for (slug, version) in [("../cv", "1.10.0"), ("owner/cv", "0.0.1"), ("owner/cv", "1.10.0-rc.1")] {
        assert!(prepare(&exe, slug, target, version, ID, |_, _| Ok(())).await.is_err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = root.path().join("link");
        symlink(&exe, &link)?;
        assert!(install_unit(&link, target).is_err());
        symlink(root.path(), stage_dir(&exe, target, ID)?)?;
        assert!(stage_dir(&exe, target, ID).is_err());
    }
    http.assert_nothing_sent();
    Ok(())
}

#[laravel::test]
async fn mac_bundle_is_closed_and_rechecked(_app: Application) -> laravel::Result<()> {
    let root = tempfile::tempdir()?;
    let mac_exe = root.path().join("CV test #1").join(MAC_EXE);
    fs::create_dir_all(mac_exe.parent().unwrap())?;
    fs::write(&mac_exe, b"original")?;
    let dir = stage_dir(&mac_exe, Target::MacArm64, ID)?;
    let download = || prepare(&mac_exe, "owner/cv", Target::MacArm64, "1.10.0", ID, |_, _| Ok(()));
    let valid = mac_zip(&MAC_FILES)?;
    let mut invalid = vec![mac_zip(&MAC_FILES[..4])?];
    for extra in [
        "../escape",
        "CV.app/Contents/Resources/other",
        "CV.app/Contents/./Info.plist",
    ] {
        let mut names = MAC_FILES.to_vec();
        names.push(extra);
        invalid.push(mac_zip(&names)?);
    }
    // ZipWriter refuses duplicate names; turn a sixth entry into another Info.plist.
    let mut names = MAC_FILES.to_vec();
    names.push("CV.app/Contents/Xnfo.plist");
    let mut duplicate = mac_zip(&names)?;
    for i in 0..duplicate.len() - 10 {
        if &duplicate[i..i + 10] == b"Xnfo.plist" {
            duplicate[i] = b'I';
        }
    }
    invalid.push(duplicate);
    let central = valid.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    for kind in [0xa0, 0x10] {
        // symlink, FIFO
        let mut special = valid.clone();
        special[central + 41] |= kind;
        invalid.push(special);
    }
    let mut oversized = valid.clone();
    oversized[central + 24..central + 28].copy_from_slice(&1_073_741_825u32.to_le_bytes());
    invalid.push(oversized);
    let mut alias = valid.clone();
    let local_name = alias.windows(5).position(|w| w == b"MacOS").unwrap();
    alias[local_name..local_name + 5].copy_from_slice(b"../..");
    invalid.push(alias);
    let mut rejected_bundles = Vec::new();
    for bytes in invalid {
        let _http = fake_download("cv-macos-arm64.zip", &bytes, client::response().body(bytes.clone()));
        rejected_bundles.push(download().await);
        assert!(!dir.exists());
    }
    assert!(rejected_bundles.iter().all(Result::is_err));
    assert!(!dir.parent().unwrap().join("escape").exists());

    let _http = fake_download("cv-macos-arm64.zip", &valid, client::response().body(valid.clone()));
    let tampered = download().await?;
    let extra = dir.join("CV.app/Contents/Resources/extra");
    fs::write(&extra, b"extra")?;
    assert!(verify_staged(&mac_exe, Target::MacArm64, &tampered).is_err());
    fs::remove_file(extra)?;
    #[cfg(unix)]
    {
        let icon = dir.join("CV.app/Contents/Resources/CV.icns");
        let outside = root.path().join("icon");
        fs::rename(&icon, &outside)?;
        std::os::unix::fs::symlink(&outside, &icon)?;
        assert!(verify_staged(&mac_exe, Target::MacArm64, &tampered).is_err());
        fs::remove_file(&icon)?;
        fs::rename(outside, icon)?;
    }
    fs::write(dir.join(MAC_EXE), vec![0; MAC_EXE.len()])?;
    assert!(verify_staged(&mac_exe, Target::MacArm64, &tampered).is_err());
    assert_eq!(fs::read(&mac_exe)?, b"original");
    Ok(())
}

#[test]
fn legacy_state_without_phase_loads_idle_and_phase_is_snake_case() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config");
    fs::create_dir_all(&config)?;
    fs::write(
        config.join(UPDATES_FILE),
        br#"{"version":1,"dismissed_version":"1.9.0"}"#,
    )?;
    let legacy = load_state(&config);
    assert_eq!(legacy.phase, Phase::Idle);
    assert_eq!(legacy.dismissed_version.as_deref(), Some("1.9.0"));

    let stage = Stage {
        id: "a".repeat(32),
        version: "1.10.0".into(),
        asset: "cv-linux-x64".into(),
        sha256: [1; 32],
    };
    let downloading = Phase::Downloading {
        id: "a".repeat(32),
        received: 5,
        total: Some(10),
    };
    let state = UpdateState {
        phase: downloading.clone(),
        ..Default::default()
    };
    save_state(&config, &state)?;
    let raw: serde_json::Value = serde_json::from_str(&fs::read_to_string(config.join(UPDATES_FILE))?)?;
    assert_eq!(
        raw["phase"],
        json!({"downloading": {"id": "a".repeat(32), "received": 5, "total": 10}})
    );
    assert_eq!(load_state(&config).phase, downloading);
    assert_eq!(
        serde_json::to_value(Phase::Downloading {
            id: "a".repeat(32),
            received: 1,
            total: None,
        })?,
        json!({"downloading": {"id": "a".repeat(32), "received": 1, "total": null}})
    );
    assert_eq!(
        serde_json::to_value(Phase::Ready(stage.clone()))?,
        json!({"ready": stage})
    );
    assert_eq!(
        serde_json::to_value(Phase::Failed(Failure::Network))?,
        json!({"failed": "network"})
    );
    assert_eq!(serde_json::from_value::<Phase>(json!("idle"))?, Phase::Idle);
    assert_eq!(
        serde_json::from_value::<Phase>(json!({"failed": "integrity"}))?,
        Phase::Failed(Failure::Integrity)
    );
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

    assert_eq!(
        dismiss_key(&config, release_key("1.9.0").expect("stale key")).expect("stale dismiss"),
        None,
        "stale version cannot dismiss the shown notice"
    );
    assert_eq!(load_state(&config).dismissed_version, None);
    assert_eq!(
        dismiss_key(&config, release_key("1.10.0").expect("release key")).expect("dismiss"),
        Some("1.10.0".into())
    );
    let state = load_state(&config);
    assert_eq!(state.dismissed_version.as_deref(), Some("1.10.0"));
    assert!(visible_notice(&state).is_none(), "dismissed version stays hidden");

    let mut state = state;
    state.notice = Some(notice("1.11.0"));
    assert!(visible_notice(&state).is_some(), "a newer version surfaces again");
}

#[laravel::test]
async fn check_publishes_checking_and_clears_it_on_every_outcome(_app: Application) -> laravel::Result<()> {
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config");
    let current: semver::Version = "1.9.0".parse()?;
    let seen = Arc::new(Mutex::new(None));
    let seen_by_fake = seen.clone();
    let state_config = config.clone();
    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        move |_request: &client::Request| {
            *seen_by_fake.lock().expect("lock") = Some(load_state(&state_config).phase.clone());
            release_json("v1.10.0", "cv-macos-arm64.zip")
        },
    );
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
    assert!(matches!(outcome, CheckOutcome::Checked(Some(_))));
    assert_eq!(*seen.lock().expect("lock"), Some(Phase::Checking));
    assert_eq!(load_state(&config).phase, Phase::Idle);
    drop(http);

    let http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        client::failed_connection(),
    );
    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        false,
        190_000,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, CheckOutcome::Failed));
    assert_eq!(
        load_state(&config).phase,
        Phase::Idle,
        "a failed background check must not surface a failure phase"
    );
    drop(http);

    let _http = client::fake().with(
        "api.github.com/repos/owner/cv-releases/releases/latest",
        client::failed_connection(),
    );
    let outcome = check_with(
        &config,
        Some("owner/cv-releases"),
        true,
        true,
        190_001,
        &current,
        Some(Target::MacArm64),
    )
    .await;
    assert!(matches!(outcome, CheckOutcome::Failed));
    assert_eq!(load_state(&config).phase, Phase::Failed(Failure::Check));
    Ok(())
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

#[test]
fn server_update_opt_out_and_metadata_actions_stay_available() {
    use app::standalone::control::Action;
    use app::standalone::settings::Settings;

    let key = [1, 10, 0];
    assert!(Action::CheckUpdates.allowed_on_server());
    assert!(Action::DownloadUpdate(key).allowed_on_server());
    assert!(Action::DismissUpdate(key).allowed_on_server());
    assert!(!Action::InstallUpdate(key).allowed_on_server());

    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config");
    let settings = Settings {
        update_checks_enabled: false,
        ..Default::default()
    };
    settings.write(&config, 0).expect("write opted-out settings");
    assert!(!settings_enabled(&config), "server opt-out disables update checks");
    assert!(!Settings::load(&config).expect("load settings").update_checks_enabled);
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
