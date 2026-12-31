use anyhow::{Context, Result};
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// A restore holds this across its renames; ordinary single-file writes only
// take it for the final rename, after writing and syncing the sibling.
static COMMITS: Mutex<()> = Mutex::new(());

pub fn lock_commits() -> std::sync::MutexGuard<'static, ()> {
    COMMITS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write a private JSON document using a unique sibling and an atomic rename.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    write_bytes(path, &data)
}

/// Persist private bytes with mode 0600 and atomic rename (also works
/// in Android app domains, which cannot create hard links).
pub fn write_bytes(path: &Path, data: &[u8]) -> Result<()> {
    let staged = stage(path, data)?;
    let _guard = lock_commits();
    staged.install()
}

pub struct StagedFile {
    target: PathBuf,
    temporary: PathBuf,
}

impl StagedFile {
    pub fn install(self) -> Result<()> {
        fs::rename(&self.temporary, &self.target)
            .with_context(|| format!("replace file {}", self.target.display()))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temporary);
    }
}

pub fn stage(path: &Path, data: &[u8]) -> Result<StagedFile> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent)?;
    }
    let name = path.file_name().context("file path has no file name")?;
    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce).context("generate temporary file name")?;
    let mut temporary_name = name.to_os_string();
    temporary_name.push(format!(".{}.tmp", hex::encode(nonce)));
    let temporary = path.with_file_name(temporary_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("create temporary file {}", temporary.display()))?;
    let staged = StagedFile {
        target: path.to_owned(),
        temporary,
    };
    file.write_all(data)?;
    file.sync_all()?;
    Ok(staged)
}
