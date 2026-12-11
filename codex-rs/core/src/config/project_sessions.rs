//! Explicit opt-in to a portable, process-local conversation store.

use std::path::Path;
use std::path::PathBuf;

const LEGACY_STATE_DIR: &str = ".codex-state";
const STATE_DIR: &str = ".codex/state";
const MARKER: &str = "project-sessions-v1";

/// Find the nearest opted-in ancestor of the effective working directory.
///
/// A checked-in directory or symlink must not redirect private conversations.
/// Only a private directory and an owner-only marker made by the user count.
#[cfg(unix)]
pub fn discover_project_session_home(cwd: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    if std::env::var_os("CODEX_PROJECT_SESSIONS").as_deref() == Some(std::ffi::OsStr::new("0")) {
        return None;
    }
    let cwd = cwd.canonicalize().ok()?;
    let uid = unsafe { libc::geteuid() };
    let private_store = |home: PathBuf| {
        let dir = home.symlink_metadata().ok()?;
        let marker = home.join(MARKER).symlink_metadata().ok()?;
        (dir.is_dir()
            && dir.uid() == uid
            && dir.mode() & 0o077 == 0
            && marker.is_file()
            && marker.uid() == uid
            && marker.mode() & 0o077 == 0)
            .then_some(home)
    };
    cwd.ancestors().find_map(|ancestor| {
        // Keep existing conversations available until their idle-store cutover.
        // If two independent stores exist, don't silently switch away from the old one.
        if let Some(legacy) = private_store(ancestor.join(LEGACY_STATE_DIR)) {
            return Some(legacy);
        }
        let config_dir = ancestor.join(".codex").symlink_metadata().ok()?;
        if !config_dir.is_dir() || config_dir.uid() != uid || config_dir.mode() & 0o022 != 0 {
            return None;
        }
        private_store(ancestor.join(STATE_DIR))
    })
}

#[cfg(not(unix))]
pub fn discover_project_session_home(_cwd: &Path) -> Option<PathBuf> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn project_store_requires_private_opt_in_and_moves_with_the_tree() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let old = temp.path().join("old");
        let home = old.join(STATE_DIR);
        fs::create_dir_all(old.join("src"))?;
        fs::create_dir_all(&home)?;
        assert_eq!(discover_project_session_home(&old), None);
        fs::File::create(home.join(MARKER))?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755))?;
        assert_eq!(discover_project_session_home(&old), None);
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(home.join(MARKER), fs::Permissions::from_mode(0o644))?;
        assert_eq!(discover_project_session_home(&old), None);
        fs::set_permissions(home.join(MARKER), fs::Permissions::from_mode(0o600))?;
        assert_eq!(discover_project_session_home(&old.join("src")), Some(home));
        let new = temp.path().join("renamed");
        fs::rename(old, &new)?;
        assert_eq!(
            discover_project_session_home(&new.join("src")),
            Some(new.join(STATE_DIR))
        );
        assert_eq!(discover_project_session_home(temp.path()), None);
        Ok(())
    }

    #[test]
    fn project_store_ignores_symlinked_config_and_supports_legacy_until_cutover()
    -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let unrelated = temp.path().join("unrelated");
        let home = unrelated.join("state");
        fs::create_dir(&project)?;
        fs::create_dir_all(&home)?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        fs::File::create(home.join(MARKER))?;
        fs::set_permissions(home.join(MARKER), fs::Permissions::from_mode(0o600))?;
        std::os::unix::fs::symlink(&unrelated, project.join(".codex"))?;
        assert_eq!(discover_project_session_home(&project), None);
        let legacy = project.join(LEGACY_STATE_DIR);
        fs::rename(home, &legacy)?;
        assert_eq!(discover_project_session_home(&project), Some(legacy));
        Ok(())
    }
}
