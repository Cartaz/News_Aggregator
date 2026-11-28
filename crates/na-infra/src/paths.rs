//! XDG directory layout matching Python `config/constants.py::Paths`.

use std::path::{Path, PathBuf};

use na_core::constants::AppMeta;
use suite_platform::{PlatformError, XdgPaths, ensure_dir_0700};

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
