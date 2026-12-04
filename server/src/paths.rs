//! Where the server keeps its state. Everything hangs off one data directory
//! (`MOXIDIZE_DATA_DIR`), so there is a single place to back up, move or inspect:
//!
//! ```text
//! <data>/database/          live state (agents, runs, scenarios), JSON
//! <data>/tokens.json        issued tokens
//! <data>/workspace/files/   installers and other files agents download (curated)
//! <data>/workspace/uploads/<run_id>/   what agents upload during a run
//! <data>/archive/           evidence bundles of finished runs
//! <data>/backups/           `backup-db` output
//! ```
//! Logs and scenarios have their own settings (`MOXIDIZE_LOG_DIR`, `SCENARIOS`) because
//! they usually live elsewhere (`/var/log`, `/etc`).
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPaths {
    pub data_dir: PathBuf,
    pub database_dir: PathBuf,
    pub legacy_database_file: PathBuf,
    pub tokens_path: PathBuf,
    pub workspace_dir: PathBuf,
    pub files_dir: PathBuf,
    pub uploads_dir: PathBuf,
    pub backups_dir: PathBuf,
}

impl DataPaths {
    pub fn under(data_dir: PathBuf) -> Self {
        let workspace_dir = data_dir.join("workspace");
        Self {
            database_dir: data_dir.join("database"),
            legacy_database_file: data_dir.join("database.db"),
            tokens_path: data_dir.join("tokens.json"),
            files_dir: workspace_dir.join("files"),
            uploads_dir: workspace_dir.join("uploads"),
            backups_dir: data_dir.join("backups"),
            workspace_dir,
            data_dir,
        }
    }
}

static PATHS: OnceLock<DataPaths> = OnceLock::new();

/// Fixes the data directory for the process. Called once at startup, before anything
/// reads or writes state; later calls are ignored.
pub fn init(data_dir: PathBuf) {
    let _ = PATHS.set(DataPaths::under(data_dir));
}

/// The process's paths. Without [`init`] (unit tests) they are relative to the current
/// directory, as the server behaved before the data directory existed.
pub fn get() -> &'static DataPaths {
    PATHS.get_or_init(|| DataPaths::under(PathBuf::from(".")))
}

/// Writes `bytes` to `path` readable by the owner only. Tokens and the database hold
/// credentials, so they must not be world-readable whatever the umask says.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    open_private(path)?.write_all(bytes)
}

/// Like [`write_private`], but a crash or a full disk mid-write cannot leave `path`
/// truncated: the bytes go to a temporary file next to it, are synced to disk, and
/// replace `path` in one rename. For state that cannot be rebuilt (tokens, the
/// database snapshot).
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_private(path, bytes, true)
}

/// [`write_private_atomic`] without the sync: `path` is still never seen half written,
/// but a power cut may lose the newest write. For copies that can be rebuilt, where
/// the cost of a sync on every write is not worth it.
pub fn write_private_replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_private(path, bytes, false)
}

fn replace_private(path: &Path, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut tmp_name = path.as_os_str().to_owned();
    // A name of its own, so concurrent writers of the same file never share a temp file.
    tmp_name.push(format!(".{}.tmp", COUNTER.fetch_add(1, Ordering::Relaxed)));
    let tmp = PathBuf::from(tmp_name);
    let written = open_private(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        if sync {
            file.sync_all()?;
        }
        Ok(())
    });
    // `rename` replaces an existing file on both Unix and Windows.
    let result = written.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        // `mode` only applies to a file this call creates.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// A file agents may download: `workspace/files/<name>`, else the flat
/// `workspace/<name>` used before the split. `None` for a name that is not a plain file name.
pub fn find_in_workspace(workspace: &Path, name: &str) -> Option<PathBuf> {
    if !is_plain_file_name(name) {
        return None;
    }
    [workspace.join("files").join(name), workspace.join(name)]
        .into_iter()
        .find(|p| p.is_file())
}

/// The most recently written `uploads/<run>/<name>`, for downloading what an agent uploaded
/// (a build's output, say) without knowing which run it came from.
pub fn newest_upload(uploads: &Path, name: &str) -> Option<PathBuf> {
    if !is_plain_file_name(name) {
        return None;
    }
    std::fs::read_dir(uploads)
        .ok()?
        .flatten()
        .map(|run| run.path().join(name))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

#[derive(Debug, PartialEq, Eq)]
pub enum UploadError {
    /// The name has a separator, `..` or is empty.
    BadName,
    /// A curated file of that name exists; agents may not replace it.
    Curated,
    Io(String),
}

impl DataPaths {
    /// Where an agent's download of `name` comes from: curated files, then uploads.
    pub fn locate_download(&self, name: &str) -> Option<PathBuf> {
        find_in_workspace(&self.workspace_dir, name)
            .or_else(|| newest_upload(&self.uploads_dir, name))
    }

    /// Stores what an agent uploaded under `uploads/<run>/<name>`.
    pub fn store_upload(&self, run: &str, name: &str, body: &[u8]) -> Result<PathBuf, UploadError> {
        if !is_plain_file_name(name) {
            return Err(UploadError::BadName);
        }
        if find_in_workspace(&self.workspace_dir, name).is_some() {
            return Err(UploadError::Curated);
        }
        let dir = self
            .uploads_dir
            .join(crate::services::evidence::safe_component(run));
        std::fs::create_dir_all(&dir).map_err(|e| UploadError::Io(e.to_string()))?;
        let path = dir.join(name);
        std::fs::write(&path, body).map_err(|e| UploadError::Io(e.to_string()))?;
        Ok(path)
    }
}

/// A file name that cannot leave the directory it is joined to: no separators, no
/// `..`, no NUL, not empty.
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_hangs_off_the_data_directory() {
        let p = DataPaths::under(PathBuf::from("/var/lib/moxidize"));
        assert_eq!(p.database_dir, Path::new("/var/lib/moxidize/database"));
        assert_eq!(p.tokens_path, Path::new("/var/lib/moxidize/tokens.json"));
        assert_eq!(p.files_dir, Path::new("/var/lib/moxidize/workspace/files"));
        assert_eq!(
            p.uploads_dir,
            Path::new("/var/lib/moxidize/workspace/uploads")
        );
        assert_eq!(p.backups_dir, Path::new("/var/lib/moxidize/backups"));
    }

    #[test]
    fn only_plain_file_names_pass() {
        for ok in ["a.msi", "myapp-8.0.0-x86_64.msi", "app (1).deb"] {
            assert!(is_plain_file_name(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", "../x", "a/b", "a\\b", "..\\x", "a..b", "x\0y",
        ] {
            assert!(!is_plain_file_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn downloads_come_from_files_then_the_old_flat_folder() {
        let ws = std::env::temp_dir().join(format!("mox-ws-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("files")).unwrap();
        std::fs::write(ws.join("old.msi"), b"o").unwrap();
        std::fs::write(ws.join("new.msi"), b"flat").unwrap();
        std::fs::write(ws.join("files/new.msi"), b"curated").unwrap();
        assert_eq!(find_in_workspace(&ws, "old.msi"), Some(ws.join("old.msi")));
        assert_eq!(
            find_in_workspace(&ws, "new.msi"),
            Some(ws.join("files/new.msi"))
        );
        assert_eq!(find_in_workspace(&ws, "../x"), None);
        assert_eq!(
            find_in_workspace(&ws, "files"),
            None,
            "a directory is not a file"
        );
    }

    #[test]
    fn uploads_are_filed_by_run_and_cannot_replace_curated_files() {
        let root = std::env::temp_dir().join(format!("mox-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let p = DataPaths::under(root.clone());
        std::fs::create_dir_all(&p.files_dir).unwrap();
        std::fs::write(p.files_dir.join("installer.msi"), b"real").unwrap();

        assert_eq!(
            p.store_upload("run-1", "installer.msi", b"fake"),
            Err(UploadError::Curated)
        );
        assert_eq!(
            std::fs::read(p.files_dir.join("installer.msi")).unwrap(),
            b"real"
        );
        assert_eq!(
            p.store_upload("run-1", "../evil", b"x"),
            Err(UploadError::BadName)
        );
        let stored = p.store_upload("run/1", "out.zip", b"data").unwrap();
        assert_eq!(stored, p.uploads_dir.join("run_1/out.zip"));
        assert_eq!(p.locate_download("out.zip"), Some(stored));
        assert_eq!(
            p.locate_download("installer.msi"),
            Some(p.files_dir.join("installer.msi"))
        );
        assert_eq!(p.locate_download("../out.zip"), None);
    }

    #[test]
    fn the_newest_upload_of_a_name_wins() {
        let up = std::env::temp_dir().join(format!("mox-up-{}", std::process::id()));
        std::fs::create_dir_all(up.join("run-a")).unwrap();
        std::fs::create_dir_all(up.join("run-b")).unwrap();
        std::fs::write(up.join("run-a/out.msi"), b"a").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(up.join("run-b/out.msi"), b"b").unwrap();
        assert_eq!(
            newest_upload(&up, "out.msi"),
            Some(up.join("run-b/out.msi"))
        );
        assert_eq!(newest_upload(&up, "missing.msi"), None);
        assert_eq!(newest_upload(&up, "../out.msi"), None);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only_even_when_they_already_existed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mox-priv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.json");
        std::fs::write(&file, b"old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mox-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.json");
        std::fs::write(&file, b"old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_private_atomic(&file, b"new").unwrap();

        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
