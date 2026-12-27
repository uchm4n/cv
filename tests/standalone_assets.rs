#![cfg(feature = "standalone")]

use std::io;

#[test]
fn offline_assets_are_complete_and_self_healing() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let outside = data.path().join("keep.txt");
    std::fs::write(&outside, b"keep")?;

    let root = app::standalone::assets::prepare(data.path())?;

    assert!(root.join("resources/views/app.html").is_file());
    assert!(root.join("resources/views/cv/core.html").is_file());
    assert!(root.join("resources/views/cv/sections.html").is_file());
    assert!(root.join("resources/views/cv/classic.html").is_file());
    assert!(root.join("resources/views/cv/column.html").is_file());
    assert!(root.join("resources/views/cv/editorial.html").is_file());
    assert!(root.join("resources/views/cover_letter.html").is_file());
    assert!(root.join("resources/css/cv.css").is_file());
    assert!(root.join("public/build/manifest.json").is_file());
    assert!(root.join("public/favicon.svg").is_file());
    assert!(root.join("public/favicon.ico").is_file());
    assert!(root.join("public/fonts/InstrumentSans-Regular.ttf").is_file());
    assert!(root.join("public/fonts/InstrumentSans-Medium.ttf").is_file());
    assert!(root.join("public/fonts/InstrumentSans-SemiBold.ttf").is_file());
    assert!(root.join("public/fonts/InstrumentSans-Bold.ttf").is_file());
    assert!(root.join("public/fonts/InstrumentSerif-Regular.ttf").is_file());
    assert!(root.join("public/fonts/InstrumentSerif-Italic.ttf").is_file());
    assert!(root.join("public/fonts/Kalam-Regular.ttf").is_file());
    assert!(root.join("public/fonts/Kalam-Bold.ttf").is_file());
    assert!(root.join("public/fonts/Kalam-LICENSE.txt").is_file());
    assert!(root.join("storage/app").is_dir());
    assert!(root.join("storage/logs").is_dir());
    assert!(!root.join("public/hot").exists());
    assert!(!root.join(".env").exists());

    std::fs::write(root.join("storage/app/keep-storage.txt"), b"stored")?;

    let css = root.join("resources/css/cv.css");
    let original_css = std::fs::read(&css)?;
    std::fs::write(&css, b"corrupt")?;

    let healed = app::standalone::assets::prepare(data.path())?;

    assert_eq!(healed, root);
    assert_eq!(std::fs::read(&css)?, original_css);
    assert_eq!(std::fs::read(root.join("storage/app/keep-storage.txt"))?, b"stored");
    assert_eq!(std::fs::read(&outside)?, b"keep");
    assert!(!root.join("public/hot").exists());
    assert!(!root.join(".env").exists());

    Ok(())
}

#[test]
fn runtime_env_and_hot_files_are_refused() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let root = app::standalone::assets::prepare(data.path())?;

    std::fs::write(root.join(".env"), b"SECRET=1")?;
    assert!(app::standalone::assets::prepare(data.path()).is_err());
    std::fs::remove_file(root.join(".env"))?;

    std::fs::write(root.join("public/hot"), b"http://127.0.0.1:7003")?;
    assert!(app::standalone::assets::prepare(data.path()).is_err());
    std::fs::remove_file(root.join("public/hot"))?;

    assert_eq!(app::standalone::assets::prepare(data.path())?, root);
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinked_asset_is_refused() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let outside = data.path().join("keep.txt");
    std::fs::write(&outside, b"keep")?;
    let root = app::standalone::assets::prepare(data.path())?;

    let css = root.join("resources/css/cv.css");
    std::fs::remove_file(&css)?;
    std::os::unix::fs::symlink(&outside, &css)?;

    assert!(app::standalone::assets::prepare(data.path()).is_err());
    assert_eq!(std::fs::read(&outside)?, b"keep");

    Ok(())
}
