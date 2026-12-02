//! Where the profile and the persisted default store live on disk.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The profile holds a live login. Treat it like a credential: 0700, and refuse
/// to use it if it is readable by anyone else.
#[cfg(unix)]
pub(super) fn ensure_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)
        .with_context(|| format!("creating profile dir {}", path.display()))?;
    let mut perms = std::fs::metadata(path)?.permissions();
    if perms.mode() & 0o077 != 0 {
        perms.set_mode(0o700);
        std::fs::set_permissions(path, perms)
            .with_context(|| format!("tightening permissions on {}", path.display()))?;
    }
    Ok(())
}

/// No mode bits on Windows. `%LOCALAPPDATA%` is already per-user and inherits an ACL
/// that excludes others; the gap is that a `K_RUOKA_PROFILE` pointed somewhere
/// world-readable goes unwarned. Fixing that properly needs the Windows API.
#[cfg(windows)]
pub(super) fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("creating profile dir {}", path.display()))?;
    Ok(())
}

/// Where the login is stored, per platform convention. `K_RUOKA_PROFILE` overrides, which
/// is how the tests and the spike get a scratch profile instead of the real login.
pub fn default_profile_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("K_RUOKA_PROFILE") {
        return Ok(PathBuf::from(dir));
    }
    Ok(platform_data_dir()?.join("k-ruoka-mcp/profile"))
}

/// Where the persisted default store id is written, alongside the Chrome profile directory.
///
/// For the default layout this resolves to `<platform_data_dir>/k-ruoka-mcp/default_store`,
/// a sibling of the `profile/` sub-directory. For a custom `K_RUOKA_PROFILE` it is a
/// sibling of that directory.
#[must_use]
pub fn default_store_path(profile_dir: &Path) -> PathBuf {
    profile_dir
        .parent()
        .unwrap_or(profile_dir)
        .join("default_store")
}

#[cfg(target_os = "linux")]
pub(super) fn platform_data_dir() -> Result<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("neither XDG_DATA_HOME nor HOME is set")
}

#[cfg(target_os = "macos")]
pub(super) fn platform_data_dir() -> Result<PathBuf> {
    // Honour a deliberate XDG_DATA_HOME, else the platform convention.
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
        })
        .context("HOME is not set")
}

#[cfg(windows)]
pub(super) fn platform_data_dir() -> Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData/Local")))
        .context("neither LOCALAPPDATA nor USERPROFILE is set")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_store_sits_beside_the_profile() {
        assert_eq!(
            default_store_path(Path::new("/data/k-ruoka-mcp/profile")),
            Path::new("/data/k-ruoka-mcp/default_store")
        );
    }

    /// The profile holds a live login, so a group- or world-readable one is tightened.
    #[cfg(unix)]
    #[test]
    fn a_readable_profile_dir_is_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("k-ruoka-private-dir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode & 0o777, 0o700);
    }
}
