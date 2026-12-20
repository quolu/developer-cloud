use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Runtime configuration (config.toml). All site-specific names, paths and pins live here, never in source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Folder whose top-level directories are managed.
    pub developer_root: PathBuf,
    /// Mounted remote share root (SMB3 / NFS / any mounted path) for this host's archives.
    pub remote_root: PathBuf,
    /// Local state directory (activity DB, staging lives under developer_root).
    pub state_dir: PathBuf,
    /// Evict after this many idle seconds.
    #[serde(default = "default_idle")]
    pub idle_secs: u64,
    /// zstd level.
    #[serde(default = "default_level")]
    pub zstd_level: i32,
    /// Optional: how to (re)mount the share when remote_root is unreachable. Absent = remote_root is always mounted by the OS (UNC, fstab, ...).
    #[serde(default)]
    pub mount: Option<MountConfig>,
    /// Windows: process image base names that never trigger a restore (empty = built-in defaults).
    #[serde(default)]
    pub scanner_images: Vec<String>,
    /// Projects that are never evicted.
    #[serde(default)]
    pub pins: Vec<String>,
    /// UI language id (e.g. "ja", "pt-BR"). Empty = follow the system language.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MountConfig {
    /// `smb://user@host/share`. The password is never here: it comes from the OS credential store (docs/storage.md).
    pub share_url: String,
    /// macOS only: user-owned directory to mount on.
    pub mountpoint: Option<PathBuf>,
}

fn default_idle() -> u64 { 24 * 3600 }
fn default_level() -> i32 { 3 }

impl Config {
    pub fn load(path: &Path) -> Result<Self, crate::Error> {
        Ok(toml::from_str(&std::fs::read_to_string(path)?).map_err(|e| crate::Error::Config(e.to_string()))?)
    }
    pub fn project_dir(&self, p: &str) -> PathBuf { self.developer_root.join(p) }
    pub fn staging_dir(&self) -> PathBuf { self.developer_root.join(".devcloud-staging") }
}

fn env_path(k: &str) -> Option<PathBuf> { std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from) }
fn home() -> Option<PathBuf> { env_path("HOME").or_else(|| env_path("USERPROFILE")) }

/// Where a v2 install keeps config.toml (per-OS user config dir, no admin rights).
pub fn default_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support/devcloud/config.toml"));
    #[cfg(windows)]
    return env_path("APPDATA").map(|a| a.join("devcloud").join("config.toml"));
    #[cfg(not(any(target_os = "macos", windows)))]
    return env_path("XDG_CONFIG_HOME").or_else(|| home().map(|h| h.join(".config"))).map(|c| c.join("devcloud/config.toml"));
}

/// Where a v2 install keeps state.sqlite, locks, control socket.
pub fn default_state_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return home().map(|h| h.join("Library/Application Support/devcloud"));
    #[cfg(windows)]
    return env_path("LOCALAPPDATA").map(|a| a.join("devcloud"));
    #[cfg(not(any(target_os = "macos", windows)))]
    return env_path("XDG_DATA_HOME").or_else(|| home().map(|h| h.join(".local/share"))).map(|c| c.join("devcloud"));
}

/// The v1 location, still honoured so existing installs keep working after the upgrade.
pub fn legacy_config_path() -> Option<PathBuf> { home().map(|h| h.join(".config/devcloud/config.toml")) }

/// An existing config: the v2 default first, then the v1 location.
pub fn discover_config() -> Option<PathBuf> { [default_config_path(), legacy_config_path()].into_iter().flatten().find(|p| p.is_file()) }

impl Config {
    /// Refuses settings that would archive a folder into itself, or manage a whole home/root folder.
    pub fn validate(&self) -> Result<(), crate::Error> {
        let bad = |p: crate::Problem| Err(crate::Error::Invalid(p));
        if self.developer_root.as_os_str().is_empty() || self.remote_root.as_os_str().is_empty() || self.state_dir.as_os_str().is_empty() { return bad(crate::Problem::RootsRequired); }
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let (d, r) = (canon(&self.developer_root), canon(&self.remote_root));
        if d.parent().is_none() || home().map_or(false, |h| canon(&h) == d) { return bad(crate::Problem::RootIsHome); }
        if d.starts_with(&r) || r.starts_with(&d) { return bad(crate::Problem::RootsOverlap); }
        if self.idle_secs == 0 { return bad(crate::Problem::IdleZero); }
        if !(1..=22).contains(&self.zstd_level) { return bad(crate::Problem::ZstdRange); }
        // smb://user@host/share (or //user@host/share): a share with no user cannot be mounted
        if let Some(m) = &self.mount {
            let ok = m.share_url.trim().trim_start_matches("smb:").trim_start_matches('/').split_once('@').map_or(false, |(u, r)| !u.trim().is_empty() && !r.split('/').next().unwrap_or("").trim().is_empty());
            if !ok { return bad(crate::Problem::ShareUrlInvalid); }
        }
        Ok(())
    }

    /// config.toml.tmp then rename: a crash never leaves a half-written config. Mode 0600 on Unix. Holds no secrets (they live in the OS store).
    pub fn save_atomic(&self, path: &Path) -> Result<(), crate::Error> {
        if let Some(d) = path.parent() { std::fs::create_dir_all(d)?; }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self).map_err(|e| crate::Error::Config(e.to_string()))?)?;
        #[cfg(unix)]
        { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?; }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// P2R-F2: a share address with no user cannot be saved or started.
    #[test]
    fn share_url_needs_a_user_and_a_host() {
        let t = std::env::temp_dir().join("dc-validate-share");
        let mut c = Config { developer_root: t.join("dev"), remote_root: t.join("arch"), state_dir: t.join("st"), idle_secs: 60, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let url = |u: &str| Some(MountConfig { share_url: u.into(), mountpoint: None });
        c.mount = url("smb://kim@nas.local/share");
        assert!(c.validate().is_ok());
        for bad in ["smb://nas.local/share", "smb://@nas.local/share", "smb:// @nas.local/share", "smb://kim@/share", ""] {
            c.mount = url(bad);
            assert!(matches!(c.validate(), Err(crate::Error::Invalid(crate::Problem::ShareUrlInvalid))), "{bad:?}");
        }
    }
}
