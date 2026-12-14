use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use directories::BaseDirs;

use super::settings::Settings;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
}

impl Roots {
    /// Resolve the per-account roots from the operating system: XDG dirs on
    /// Linux, the standard Application Support/Caches/Logs roots on macOS,
    /// and the local (never roaming) AppData dir on Windows.
    pub fn discover() -> io::Result<Self> {
        let base =
            BaseDirs::new().ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home directory for this account"))?;
        Self::from_base_dirs(&base)
    }

    pub fn from_base_dirs(base: &BaseDirs) -> io::Result<Self> {
        Self::from_parts(
            Some(base.home_dir()),
            Some(base.config_dir()),
            Some(base.data_local_dir()),
            Some(base.cache_dir()),
            base.state_dir(),
        )
    }

    // Pure resolution from explicit platform dirs, so tests can pass temp
    // homes and never touch the real account directories.
    fn from_parts(
        home: Option<&Path>,
        config_dir: Option<&Path>,
        local_data_dir: Option<&Path>,
        cache_dir: Option<&Path>,
        state_dir: Option<&Path>,
    ) -> io::Result<Self> {
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let _ = state_dir;
        #[cfg(target_os = "macos")]
        {
            let home = home.ok_or_else(|| missing("home"))?;
            let config_dir = config_dir.ok_or_else(|| missing("config"))?;
            let data_dir = local_data_dir.ok_or_else(|| missing("data"))?;
            let cache_dir = cache_dir.ok_or_else(|| missing("cache"))?;
            Ok(Self {
                config: config_dir.join("CV").join("config"),
                data: data_dir.join("CV").join("data"),
                cache: cache_dir.join("CV"),
                logs: home.join("Library").join("Logs").join("CV"),
            })
        }
        #[cfg(target_os = "windows")]
        {
            let local = local_data_dir.ok_or_else(|| missing("local data"))?.join("CV");
            Ok(Self {
                config: local.join("config"),
                data: local.join("data"),
                cache: local.join("cache"),
                logs: local.join("logs"),
            })
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let config_dir = config_dir.ok_or_else(|| missing("config"))?;
            let data_dir = local_data_dir.ok_or_else(|| missing("data"))?;
            let cache_dir = cache_dir.ok_or_else(|| missing("cache"))?;
            let state = match state_dir {
                Some(state) => state.to_path_buf(),
                None => home.ok_or_else(|| missing("home"))?.join(".local").join("state"),
            };
            Ok(Self {
                config: config_dir.join("cv"),
                data: data_dir.join("cv"),
                cache: cache_dir.join("cv"),
                logs: state.join("cv").join("logs"),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (home, config_dir, local_data_dir, cache_dir, state_dir);
            Err(io::Error::new(
                ErrorKind::Unsupported,
                "unsupported platform for standalone roots",
            ))
        }
    }
}

fn missing(what: &str) -> io::Error {
    io::Error::new(ErrorKind::NotFound, format!("no {what} directory for this account"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
    pub database: PathBuf,
    pub browser_profile: PathBuf,
    pub documents: PathBuf,
    pub media: PathBuf,
    pub backups: PathBuf,
}

impl Paths {
    /// Resolve every runtime path as an absolute path. Defaults live under
    /// the data root; settings may override individual paths with absolute
    /// paths only. Relative roots or overrides are rejected outright — the
    /// launch directory is never consulted — so Unicode, spaces and '#'
    /// survive verbatim.
    pub fn resolve(roots: &Roots, settings: &Settings) -> io::Result<Self> {
        let config = absolute_path(&roots.config)?;
        let data = pick(&roots.data, &settings.paths.data)?;
        let cache = pick(&roots.cache, &settings.paths.cache)?;
        let logs = pick(&roots.logs, &settings.paths.logs)?;
        let database = match &settings.paths.database {
            Some(override_path) => absolute_path(override_path)?,
            None => data.join("database.sqlite"),
        };

        Ok(Self {
            config,
            data: data.clone(),
            cache,
            logs,
            database,
            browser_profile: pick_named(&settings.paths.browser_profile, &data, "browser-profile")?,
            documents: pick_named(&settings.paths.documents, &data, "documents")?,
            media: pick_named(&settings.paths.media, &data, "intro_media")?,
            backups: pick_named(&settings.paths.backups, &data, "backups")?,
        })
    }
}

fn pick(root: &Path, override_path: &Option<PathBuf>) -> io::Result<PathBuf> {
    match override_path {
        Some(path) => absolute_path(path),
        None => absolute_path(root),
    }
}

fn pick_named(override_path: &Option<PathBuf>, data: &Path, name: &str) -> io::Result<PathBuf> {
    match override_path {
        Some(path) => absolute_path(path),
        None => Ok(data.join(name)),
    }
}

/// Roots and overrides alike must be absolute: a relative path would be
/// resolved against the launch directory, which standalone must never read.
fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "standalone paths must be absolute",
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "standalone paths must not contain parent references",
        ));
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::settings::Settings;

    #[test]
    fn from_parts_uses_temp_dirs() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().join("home dir #1");
        let roots = Roots::from_parts(
            Some(&home),
            Some(&home.join("xdg-config")),
            Some(&home.join("xdg-data")),
            Some(&home.join("xdg-cache")),
            Some(&home.join("xdg-state")),
        )?;

        for path in [&roots.config, &roots.data, &roots.cache, &roots.logs] {
            assert!(path.is_absolute());
            assert!(path.starts_with(&home));
        }

        #[cfg(target_os = "macos")]
        assert_eq!(roots.logs, home.join("Library/Logs/CV"));
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(roots.logs, home.join("xdg-state/cv/logs"));
        #[cfg(target_os = "windows")]
        assert_eq!(roots.config, home.join("xdg-data/CV/config"));

        Ok(())
    }

    #[test]
    fn resolve_defaults_under_data() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let roots = Roots {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
            logs: dir.path().join("logs"),
        };
        let paths = Paths::resolve(&roots, &Settings::default())?;
        assert_eq!(paths.database, roots.data.join("database.sqlite"));
        assert_eq!(paths.browser_profile, roots.data.join("browser-profile"));
        assert_eq!(paths.documents, roots.data.join("documents"));
        assert_eq!(paths.media, roots.data.join("intro_media"));
        assert_eq!(paths.backups, roots.data.join("backups"));
        Ok(())
    }
}
