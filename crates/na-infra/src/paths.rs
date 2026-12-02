//! XDG directory layout and safekeeping of unreadable user files.

use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use na_core::constants::AppMeta;
use suite_platform::{PlatformError, XdgPaths, atomic_write_bytes, ensure_dir_0700};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub site_icon_cache_dir: PathBuf,
    pub settings_file: PathBuf,
    pub feeds_file: PathBuf,
    pub log_file: PathBuf,
}

impl AppPaths {
    pub fn from_xdg() -> Self {
        let xdg = XdgPaths::for_app(AppMeta::NAME);
        Self::from_dirs(xdg.config_dir, xdg.data_dir, xdg.state_dir)
    }

    pub fn in_root(root: &Path) -> Self {
        Self::from_dirs(
            root.join("config").join(AppMeta::NAME),
            root.join("data").join(AppMeta::NAME),
            root.join("state").join(AppMeta::NAME),
        )
    }

    pub fn from_dirs(config_dir: PathBuf, data_dir: PathBuf, state_dir: PathBuf) -> Self {
        let site_icon_cache_dir = data_dir.join("site-icons");
        let settings_file = config_dir.join("settings.json");
        let feeds_file = data_dir.join("feeds.json");
        let log_file = state_dir.join("app.log");
        Self {
            config_dir,
            data_dir,
            state_dir,
            site_icon_cache_dir,
            settings_file,
            feeds_file,
            log_file,
        }
    }

    pub fn ensure_user_dirs(&self) -> Result<(), PlatformError> {
        ensure_dir_0700(&self.config_dir)?;
        ensure_dir_0700(&self.data_dir)?;
        ensure_dir_0700(&self.state_dir)?;
        ensure_dir_0700(&self.site_icon_cache_dir)?;
        Ok(())
    }
}

/// Copy a damaged user file next to itself before anything can overwrite it.
///
/// The name depends on the file's modification time, so restarting with the same
/// damaged file does not pile up copies.
pub fn back_up_damaged_file(path: &Path) -> io::Result<PathBuf> {
    let content = std::fs::read(path)?;
    let modified = std::fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs());
    let mut base = path.as_os_str().to_os_string();
    base.push(format!(".corrupt-{modified}"));

    for attempt in 0..100 {
        let mut name = base.clone();
        if attempt > 0 {
            name.push(format!("-{attempt}"));
        }
        let backup = PathBuf::from(name);
        match std::fs::read(&backup) {
            Ok(existing) if existing == content => return Ok(backup),
            // Another damaged version saved within the same second.
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                atomic_write_bytes(&backup, &content, 0o600).map_err(io::Error::other)?;
                return Ok(backup);
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("troppe copie del file danneggiato"))
}
