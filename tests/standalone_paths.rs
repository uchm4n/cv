#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};

use app::config::services::RuntimePaths;
use app::standalone::settings::{
    InstallationSecrets, InstallationState, PathOverrides, ensure_installation, installation_state,
    mark_installation_ready,
};
use app::standalone::{Paths, Roots, Settings};

fn temp_home() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn roots_under(home: &Path) -> Roots {
    Roots {
        config: home.join("config"),
        data: home.join("data"),
        cache: home.join("cache"),
        logs: home.join("logs"),
    }
}

fn write_valid_settings(config: &Path) -> Settings {
    let settings = Settings {
        revision: 0,
        ..Settings::default()
    };
    settings.write(config, 0).expect("write settings");
    Settings::load(config).expect("load settings")
}

#[test]
fn paths_ignore_hostile_launch_directory() -> std::io::Result<()> {
    let home_dir = temp_home();
    // A home carrying Unicode, spaces and '#' must survive resolution verbatim.
    let home = home_dir.path().join("ünïcode home #1");
    let roots = roots_under(&home);
    let loaded = write_valid_settings(&roots.config);

    // The hostile launch directory: a bogus .env, a public/hot file and a sentinel.
    let hostile_dir = temp_home();
    let hostile = hostile_dir.path();
    std::fs::write(
        hostile.join(".env"),
        "APP_KEY=base64:bogus\nDATABASE_URL=postgres://evil.invalid/db\n",
    )?;
    std::fs::create_dir_all(hostile.join("public"))?;
    std::fs::write(hostile.join("public/hot"), "http://127.0.0.1:7003")?;
    std::fs::write(hostile.join("sentinel.txt"), b"keep")?;

    let paths = Paths::resolve(&roots, &loaded)?;

    assert_eq!(paths.database, roots.data.join("database.sqlite"));
    assert!(paths.browser_profile.starts_with(&roots.data));
    assert_eq!(paths.config, roots.config);
    assert_eq!(paths.data, roots.data);
    assert_eq!(paths.cache, roots.cache);
    assert_eq!(paths.logs, roots.logs);
    assert_eq!(paths.browser_profile, roots.data.join("browser-profile"));
    assert_eq!(paths.documents, roots.data.join("documents"));
    assert_eq!(paths.media, roots.data.join("intro_media"));
    assert_eq!(paths.backups, roots.data.join("backups"));
    for path in [
        &paths.config,
        &paths.data,
        &paths.cache,
        &paths.logs,
        &paths.database,
        &paths.browser_profile,
        &paths.documents,
        &paths.media,
        &paths.backups,
    ] {
        assert!(path.is_absolute(), "path is not absolute: {path:?}");
        assert!(
            !path.starts_with(hostile),
            "path leaked into hostile launch directory: {path:?}"
        );
    }

    // Hostile files were neither read (settings came from the bootstrap dir)
    // nor modified.
    assert_eq!(Settings::load(&roots.config)?.revision, loaded.revision);
    assert_eq!(std::fs::read(hostile.join("sentinel.txt"))?, b"keep");
    assert!(std::fs::read_to_string(hostile.join(".env"))?.contains("bogus"));

    Ok(())
}

#[test]
fn settings_corruption_is_not_a_reset() -> std::io::Result<()> {
    let dir = temp_home();
    let corrupt = dir.path().join("config");
    std::fs::create_dir_all(&corrupt)?;
    std::fs::write(corrupt.join("settings.json"), b"{ not json")?;
    let before = std::fs::read(corrupt.join("settings.json"))?;

    assert!(Settings::load(&corrupt).is_err());
    assert_eq!(std::fs::read(corrupt.join("settings.json"))?, before);

    // A write against a corrupt file must also refuse rather than reset it.
    assert!(Settings::default().write(&corrupt, 0).is_err());
    assert_eq!(std::fs::read(corrupt.join("settings.json"))?, before);

    Ok(())
}

#[test]
fn cache_round_trip_uses_same_root() -> std::io::Result<()> {
    let home_dir = temp_home();
    let home = home_dir.path().join("home #1");
    let roots = roots_under(&home);
    std::fs::create_dir_all(&roots.data)?;
    let loaded = write_valid_settings(&roots.config);
    let paths = Paths::resolve(&roots, &loaded)?;

    let runtime_assets = app::standalone::assets::prepare(&roots.data)?;
    assert!(runtime_assets.starts_with(roots.data.join("runtime")));

    // Write through the resolved cache root, then force an asset heal (a new
    // runtime extraction) and read the same cache file back afterwards.
    let cache_file = paths.cache.join("cv/cached.pdf");
    std::fs::create_dir_all(cache_file.parent().expect("parent"))?;
    std::fs::write(&cache_file, b"cached-pdf")?;

    let css = runtime_assets.join("resources/css/cv.css");
    std::fs::write(&css, b"corrupt")?;
    let healed = app::standalone::assets::prepare(&roots.data)?;
    assert_eq!(healed, runtime_assets);

    assert!(!cache_file.starts_with(&runtime_assets));
    assert!(!paths.cache.starts_with(&runtime_assets));
    assert_eq!(std::fs::read(&cache_file)?, b"cached-pdf");

    Ok(())
}

#[test]
fn settings_write_enforces_expected_revision() -> std::io::Result<()> {
    let dir = temp_home();
    let config = dir.path().join("config");

    let first = Settings::default();
    first.write(&config, 0)?;
    let loaded = Settings::load(&config)?;
    assert_eq!(loaded.revision, 1);
    assert_eq!(loaded.version, 1);

    // A stale writer that expected revision 0 must not overwrite revision 1.
    let stale_bytes = std::fs::read(config.join("settings.json"))?;
    let mut stale = loaded.clone();
    stale.paths.data = Some(config.join("elsewhere"));
    assert!(stale.write(&config, 0).is_err());
    assert_eq!(std::fs::read(config.join("settings.json"))?, stale_bytes);

    // The current holder advances the revision monotonically.
    let mut next = loaded.clone();
    next.paths.data = Some(config.join("elsewhere"));
    next.write(&config, loaded.revision)?;
    let reloaded = Settings::load(&config)?;
    assert_eq!(reloaded.revision, loaded.revision + 1);
    assert_eq!(reloaded.paths.data, next.paths.data);

    Ok(())
}

#[test]
fn settings_reject_future_version_without_rewriting() -> std::io::Result<()> {
    let dir = temp_home();
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config)?;
    std::fs::write(config.join("settings.json"), br#"{"version":99,"revision":7}"#)?;
    let before = std::fs::read(config.join("settings.json"))?;

    assert!(Settings::load(&config).is_err());
    assert_eq!(std::fs::read(config.join("settings.json"))?, before);

    Ok(())
}

#[test]
fn paths_resolve_absolute_overrides_and_reject_relative() -> std::io::Result<()> {
    let home_dir = temp_home();
    let home = home_dir.path().join("ünïcode #home");
    let roots = roots_under(&home);

    let media = home.join("my media #2/intro_media");
    let settings = Settings {
        paths: PathOverrides {
            media: Some(media.clone()),
            ..PathOverrides::default()
        },
        ..Settings::default()
    };

    let paths = Paths::resolve(&roots, &settings)?;
    assert_eq!(paths.media, media);
    assert_eq!(paths.database, roots.data.join("database.sqlite"));

    // Round-trip through settings.json: Unicode, spaces and '#' survive.
    settings.write(&roots.config, 0)?;
    let loaded = Settings::load(&roots.config)?;
    assert_eq!(loaded.paths.media, Some(media.clone()));
    assert_eq!(Paths::resolve(&roots, &loaded)?.media, media);

    let mut relative = Settings::default();
    relative.paths.media = Some(PathBuf::from("relative/media"));
    assert!(Paths::resolve(&roots, &relative).is_err());

    Ok(())
}

#[test]
fn paths_reject_relative_roots() -> std::io::Result<()> {
    let dir = temp_home();
    let good = roots_under(dir.path().join("home").as_path());

    for mutate in [
        (|roots: &mut Roots| roots.config = PathBuf::from("relative/config")) as fn(&mut Roots),
        (|roots: &mut Roots| roots.data = PathBuf::from("relative/data")) as fn(&mut Roots),
        (|roots: &mut Roots| roots.cache = PathBuf::from("relative/cache")) as fn(&mut Roots),
        (|roots: &mut Roots| roots.logs = PathBuf::from("relative/logs")) as fn(&mut Roots),
    ] {
        let mut roots = good.clone();
        mutate(&mut roots);
        assert!(
            Paths::resolve(&roots, &Settings::default()).is_err(),
            "relative root must be rejected, not resolved against the launch directory: {roots:?}"
        );
    }

    Ok(())
}

#[test]
fn runtime_paths_fallbacks_match_hosted_layout() {
    let dir = temp_home();
    let base_buf = dir.path().join("hosted-app");
    let base = base_buf.as_path();
    let hosted = RuntimePaths {
        cache_dir: None,
        apply_dir: None,
        documents_dir: None,
        standalone_config_dir: None,
        standalone_generation: None,
        standalone_credential_locator: None,
        standalone_credential_token: None,
        standalone_ai_revision: None,
        standalone_data_dir: None,
        standalone_logs_dir: None,
        standalone_database_path: None,
        standalone_backups_dir: None,
        release_repository: None,
        disable_startup_registration: None,
    };
    assert_eq!(hosted.cache_root(base), base.join("storage/app"));
    assert_eq!(hosted.pdf_cache_dir(base, "cv"), base.join("storage/app/cv"));
    assert_eq!(
        hosted.pdf_cache_dir(base, "cover-letter"),
        base.join("storage/app/cover-letter")
    );
    assert_eq!(hosted.picker_dir(base), base.join("storage/app/picker"));
    assert_eq!(hosted.favicon_dir(base), base.join("storage/app/favicons"));
    assert_eq!(hosted.apply_dir(base), base.join("storage/app/apply"));
    assert_eq!(hosted.documents_dir(base), base.join("storage/app/documents"));
    assert_eq!(
        hosted.favicon_file(base, "storage/app/favicons/7.png"),
        Some(base.join("storage/app/favicons/7.png"))
    );
    assert_eq!(hosted.favicon_file(base, "../escape.png"), None);
    assert_eq!(hosted.favicon_file(base, "/etc/passwd"), None);
    assert_eq!(hosted.favicon_file(base, "storage/app/favicons/../escape.png"), None);

    let cache = dir.path().join("cv cache #1");
    let standalone = RuntimePaths {
        cache_dir: Some(cache.to_string_lossy().into_owned()),
        apply_dir: Some(cache.join("apply").to_string_lossy().into_owned()),
        documents_dir: Some(cache.join("documents").to_string_lossy().into_owned()),
        standalone_config_dir: None,
        standalone_generation: None,
        standalone_credential_locator: None,
        standalone_credential_token: None,
        standalone_ai_revision: None,
        standalone_data_dir: None,
        standalone_logs_dir: None,
        standalone_database_path: None,
        standalone_backups_dir: None,
        release_repository: None,
        disable_startup_registration: None,
    };
    assert_eq!(standalone.cache_root(base), cache);
    assert_eq!(standalone.pdf_cache_dir(base, "cv"), cache.join("cv"));
    assert_eq!(
        standalone.favicon_file(base, "storage/app/favicons/7.png"),
        Some(cache.join("favicons/7.png"))
    );
    assert_eq!(standalone.apply_dir(base), cache.join("apply"));
}

#[test]
fn installation_secrets_are_independent_and_required_when_ready() -> std::io::Result<()> {
    use base64::Engine as _;

    let dir = temp_home();
    let config = dir.path().join("config");

    assert_eq!(installation_state(&config)?, InstallationState::New);

    let (marker, secrets) = ensure_installation(&config)?;
    assert_eq!(installation_state(&config)?, InstallationState::Interrupted);
    assert!(!marker.installation_id.is_empty());

    let decoded = base64::engine::general_purpose::STANDARD
        .decode(secrets.app_key.strip_prefix("base64:").expect("app key prefix"))
        .expect("app key decodes");
    assert_eq!(decoded.len(), 32);
    for value in [
        &secrets.reverb_app_id,
        &secrets.reverb_app_key,
        &secrets.reverb_app_secret,
    ] {
        assert!(!value.is_empty());
        assert_ne!(value, &secrets.app_key);
    }
    assert_ne!(secrets.reverb_app_id, secrets.reverb_app_key);
    assert_ne!(secrets.reverb_app_key, secrets.reverb_app_secret);
    assert_ne!(secrets.reverb_app_id, secrets.reverb_app_secret);
    assert_eq!(secrets.reverb_app_key.len(), 64, "reverb app key is 32-byte hex");
    assert!(
        secrets
            .reverb_app_key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "reverb app key must be URL-path-safe lowercase hex"
    );

    // Re-ensuring an interrupted install reuses the same secrets.
    let (_, again) = ensure_installation(&config)?;
    assert_eq!(again.app_key, secrets.app_key);

    // An interrupted install with a deleted settings.json recreates defaults.
    std::fs::remove_file(config.join("settings.json"))?;
    ensure_installation(&config)?;
    assert!(config.join("settings.json").is_file());

    mark_installation_ready(&config)?;
    assert_eq!(installation_state(&config)?, InstallationState::Ready);

    // A ready install with a deleted settings.json is fatal, never recreated.
    std::fs::remove_file(config.join("settings.json"))?;
    assert!(ensure_installation(&config).is_err());
    assert!(!config.join("settings.json").exists());

    // A ready install with missing secrets is fatal, never silently regenerated.
    std::fs::write(config.join("settings.json"), br#"{"version":1,"revision":1}"#)?;
    std::fs::remove_file(config.join("secrets.json"))?;
    assert!(ensure_installation(&config).is_err());

    Ok(())
}

#[test]
fn legacy_reverb_key_is_rotated_once_and_other_secrets_survive() -> std::io::Result<()> {
    let dir = temp_home();
    let config = dir.path().join("config");
    let (_, generated) = ensure_installation(&config)?;
    mark_installation_ready(&config)?;

    let legacy_key = "kS5OyyMErpAKcsOO6Lr7j0sO5o3pzj/L3Yb5+mRaO1k=";
    InstallationSecrets {
        reverb_app_key: legacy_key.into(),
        ..generated.clone()
    }
    .write(&config)?;

    let (_, repaired) = ensure_installation(&config)?;
    assert_ne!(repaired.reverb_app_key, legacy_key);
    assert_eq!(repaired.reverb_app_key.len(), 64);
    assert!(
        repaired
            .reverb_app_key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert_eq!(repaired.app_key, generated.app_key);
    assert_eq!(repaired.reverb_app_id, generated.reverb_app_id);
    assert_eq!(repaired.reverb_app_secret, generated.reverb_app_secret);
    assert_eq!(InstallationSecrets::load(&config)?, repaired);

    let (_, again) = ensure_installation(&config)?;
    assert_eq!(again, repaired, "rotation is one-time and idempotent");

    InstallationSecrets {
        reverb_app_key: "legacy_key-safe-1".into(),
        ..repaired.clone()
    }
    .write(&config)?;
    let (_, preserved) = ensure_installation(&config)?;
    assert_eq!(
        preserved.reverb_app_key, "legacy_key-safe-1",
        "already URL-safe legacy keys are preserved"
    );

    Ok(())
}

#[test]
fn interrupted_install_with_legacy_reverb_key_is_repaired() -> std::io::Result<()> {
    let dir = temp_home();
    let config = dir.path().join("config");
    let (_, generated) = ensure_installation(&config)?;
    assert_eq!(installation_state(&config)?, InstallationState::Interrupted);

    let legacy_key = "legacy/reverb+key=";
    InstallationSecrets {
        reverb_app_key: legacy_key.into(),
        ..generated.clone()
    }
    .write(&config)?;

    let (_, repaired) = ensure_installation(&config)?;
    assert_ne!(repaired.reverb_app_key, legacy_key);
    assert!(
        repaired
            .reverb_app_key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert_eq!(repaired.app_key, generated.app_key);
    assert_eq!(repaired.reverb_app_id, generated.reverb_app_id);
    assert_eq!(repaired.reverb_app_secret, generated.reverb_app_secret);
    assert_eq!(InstallationSecrets::load(&config)?, repaired);

    Ok(())
}

/// Child-process probe for `discover_uses_temp_home_in_child_process`: only
/// asserts when the parent test spawned this binary with a temp HOME/XDG set
/// in the child's own environment. In every normal run it is a no-op pass.
#[test]
fn discover_child_probe() {
    let Ok(home_raw) = std::env::var("CV_RUST_PATH_PROBE_HOME") else {
        return;
    };
    let home = PathBuf::from(home_raw);
    let _ = &home;
    let roots = Roots::discover().expect("discover roots in child");

    #[cfg(target_os = "macos")]
    let expected = (
        home.join("Library/Application Support/CV/config"),
        home.join("Library/Application Support/CV/data"),
        home.join("Library/Caches/CV"),
        home.join("Library/Logs/CV"),
    );
    #[cfg(target_os = "windows")]
    let expected = {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Globalization::lstrlenW;
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};
        use windows_sys::core::PWSTR;

        // Independent of both the child env and the `directories` code under
        // test: ask the shell directly for LocalAppData, the known folder
        // production resolves through directories/dirs-sys.
        let local = unsafe {
            let mut path_ptr: PWSTR = std::ptr::null_mut();
            let result = SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut path_ptr);
            assert!(result == 0, "SHGetKnownFolderPath(FOLDERID_LocalAppData) failed");
            let len = lstrlenW(path_ptr) as usize;
            let wide = std::slice::from_raw_parts(path_ptr, len);
            let path = PathBuf::from(std::ffi::OsString::from_wide(wide));
            CoTaskMemFree(path_ptr as *const c_void);
            path
        };
        (
            local.join("CV/config"),
            local.join("CV/data"),
            local.join("CV/cache"),
            local.join("CV/logs"),
        )
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let expected = (
        PathBuf::from(std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME in child")).join("cv"),
        PathBuf::from(std::env::var("XDG_DATA_HOME").expect("XDG_DATA_HOME in child")).join("cv"),
        PathBuf::from(std::env::var("XDG_CACHE_HOME").expect("XDG_CACHE_HOME in child")).join("cv"),
        PathBuf::from(std::env::var("XDG_STATE_HOME").expect("XDG_STATE_HOME in child")).join("cv/logs"),
    );
    #[cfg(not(any(unix, windows)))]
    let expected = (home.clone(), home.clone(), home.clone(), home.clone());

    assert_eq!(roots.config, expected.0);
    assert_eq!(roots.data, expected.1);
    assert_eq!(roots.cache, expected.2);
    assert_eq!(roots.logs, expected.3);
}

#[test]
fn discover_uses_temp_home_in_child_process() -> std::io::Result<()> {
    let home_dir = temp_home();
    let home = home_dir.path().join("discover home #1");
    let hostile_dir = temp_home();
    std::fs::write(hostile_dir.path().join(".env"), "HOME=/nowhere\n")?;

    let exe = std::env::current_exe()?;
    let output = std::process::Command::new(exe)
        .args(["--exact", "discover_child_probe", "--nocapture"])
        .current_dir(hostile_dir.path())
        .env("CV_RUST_PATH_PROBE_HOME", &home)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("LOCALAPPDATA", home.join("AppData/Local"))
        .output()?;

    assert!(
        output.status.success(),
        "child probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(())
}
