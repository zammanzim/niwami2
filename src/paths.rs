//! On-disk locations owned by Niwami2.
//!
//! The identifiers here are deliberately distinct from the reference client
//! (`app.niwami.niwami`): this application keeps its own roaming directory,
//! device store, archive and Windows Credential Manager service.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;

pub const QUALIFIER: &str = "app";
pub const ORGANIZATION: &str = "niwami";
pub const APPLICATION: &str = "niwami2";

/// Environment variable that overrides the data directory (used by tests and
/// portable setups). The `--data-dir` CLI flag takes precedence over it.
pub const DATA_DIR_ENV: &str = "NIWAMI2_DATA_DIR";

/// Resolved paths for one installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Uses the OS roaming data directory (or `NIWAMI2_DATA_DIR` when set).
    pub fn discover() -> Result<Self> {
        if let Some(root) = std::env::var_os(DATA_DIR_ENV).filter(|value| !value.is_empty()) {
            return Ok(Self::with_root(PathBuf::from(root)));
        }
        let project = ProjectDirs::from(QUALIFIER, ORGANIZATION, APPLICATION)
            .context("Direktori data aplikasi tidak dapat ditentukan")?;
        Ok(Self::with_root(project.data_dir().to_path_buf()))
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Single-account storage for the Phase 1 MVP.
    pub fn account_dir(&self) -> PathBuf {
        self.root.join("account")
    }

    /// whatsapp-rust's SQLite device store (session keys and identity).
    pub fn device_store_path(&self) -> PathBuf {
        self.account_dir().join("device.db")
    }

    /// SQLCipher-encrypted chat archive.
    pub fn archive_path(&self) -> PathBuf {
        self.account_dir().join("archive.db")
    }

    /// Downloaded media, thumbnails and files sent from this PC.
    pub fn media_dir(&self) -> PathBuf {
        self.account_dir().join("media")
    }

    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(self.account_dir())
            .with_context(|| format!("Tidak dapat membuat folder data {}", self.root.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::AppPaths;

    #[test]
    fn paths_live_under_the_account_folder() {
        let paths = AppPaths::with_root("C:/data/niwami2-test");
        assert_eq!(paths.account_dir(), paths.root().join("account"));
        assert!(paths.device_store_path().ends_with("account/device.db"));
        assert!(paths.archive_path().ends_with("account/archive.db"));
        assert_eq!(paths.media_dir(), paths.account_dir().join("media"));
    }
}
