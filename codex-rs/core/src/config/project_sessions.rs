//! Discovery is read-only. Only a local, persistent session launch may create a store.

use std::path::Path;
use std::path::PathBuf;

const LEGACY_STATE_DIR: &str = ".codex-state";
const STATE_DIR: &str = ".codex/state";
const MARKER: &str = "project-sessions-v1";

#[cfg(unix)]
fn automatic_root(cwd: &Path, home: &Path) -> Option<PathBuf> {
    let relative = cwd.strip_prefix(home).ok()?;
    let first = relative.components().next()?.as_os_str().to_str()?;
    if first.starts_with('.')
        || matches!(first, "tmp" | "Temp")
        || relative.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some(".codex" | ".codex-state" | ".git")
            )
        })
    {
        return None;
    }
    let container = home.join(first);
    let boundary = if matches!(first, "Dev" | "tasks" | "repos") {
        container.as_path()
    } else {
        home
    };
    if cwd == boundary {
        return None;
    }
    let root = cwd
        .ancestors()
        .take_while(|path| *path != boundary)
        .find(|path| path.join(".git").symlink_metadata().is_ok())
        .unwrap_or(cwd);
    Some(root.to_owned())
}

#[cfg(unix)]
fn candidate(cwd: &Path) -> Option<PathBuf> {
    if std::env::var_os("CODEX_PROJECT_SESSIONS").as_deref() == Some(std::ffi::OsStr::new("0")) {
        return None;
    }
    automatic_root(
        &cwd.canonicalize().ok()?,
        &dirs::home_dir()?.canonicalize().ok()?,
    )
}

/// Decide on embedded startup without writing anything during daemon selection.
pub fn may_use_project_sessions(cwd: &Path) -> bool {
    #[cfg(unix)]
    if candidate(cwd).is_some() {
        return true;
    }
    discover_project_session_home(cwd).is_some()
}

impl super::Config {
    pub async fn initialize_project_sessions(&mut self) {
        #[cfg(unix)]
        {
            if self.ephemeral
                || self.project_session_home.is_some()
                || self
                    .config_layer_stack
                    .requirements_toml()
                    .sqlite_home
                    .is_some()
            {
                return;
            }
            let Some(root) = candidate(self.cwd.as_path()) else {
                return;
            };
            if root.starts_with(self.codex_home.as_path()) {
                return;
            }
            match initialize(&root, &self.sqlite).await {
                Ok(path) => {
                    self.sqlite = self.sqlite.for_project_sessions(path.clone());
                    self.project_session_home = Some(path);
                }
                Err(error) => self.startup_warnings.push(format!(
                    "Using global Codex history for {}: {error}",
                    root.display()
                )),
            }
        }
    }
}

#[cfg(unix)]
async fn initialize(
    root: &Path,
    sqlite: &codex_state::SqliteConfig,
) -> anyhow::Result<super::AbsolutePathBuf> {
    if sqlite
        .has_project_threads(root, root.join(".git").exists())
        .await?
    {
        anyhow::bail!("existing global chats need migration before creating a local store");
    }
    let root = root.to_owned();
    let path = tokio::task::spawn_blocking(move || create_store(&root)).await??;
    Ok(super::AbsolutePathBuf::try_from(path)?)
}

#[cfg(unix)]
fn create_store(root: &Path) -> std::io::Result<PathBuf> {
    use std::fs;
    use std::io::Error;
    use std::io::ErrorKind;
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::OpenOptionsExt;

    let uid = unsafe { libc::geteuid() };
    let safe = |dir: &fs::Metadata| dir.is_dir() && dir.uid() == uid && dir.mode() & 0o022 == 0;
    if !safe(&root.symlink_metadata()?) {
        return Err(Error::other("unsafe project ownership or permissions"));
    }
    let config = root.join(".codex");
    let mkdir = |path: &Path| fs::DirBuilder::new().mode(0o700).create(path);
    match mkdir(&config) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let directory = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(&config)?;
    if !safe(&directory.metadata()?) {
        return Err(Error::other("unsafe .codex ownership or permissions"));
    }
    // Serialize first launches. Never claim a pre-existing, unmarked state directory.
    directory.lock()?;
    if let Some(existing) = discover_project_session_home(root) {
        return Ok(existing);
    }
    let state = root.join(STATE_DIR);
    mkdir(&state).map_err(|err| Error::new(err.kind(), format!("{}: {err}", state.display())))?;
    let private_file = |name: &str| {
        fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(state.join(name))
    };
    private_file(".gitignore")?.write_all(b"*\n")?;
    // Publish last. An interrupted initialization must not be mistaken for a store.
    private_file(MARKER)?;
    Ok(state)
}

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
