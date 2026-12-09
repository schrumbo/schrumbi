//! The key Moodle handed out, kept per computer user outside every study folder, readable only by that user. Never the password.
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Who is signed in where. The key never shows up in a debug print.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub site: String,
    pub token: String,
    pub sitename: String,
    pub user: i64,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("site", &self.site).field("sitename", &self.sitename).field("user", &self.user).field("token", &"•••").finish()
    }
}

fn file() -> Option<PathBuf> {
    super::super::prefs::config_dir().map(|d| d.join("moodle-key.json"))
}

pub fn load() -> Option<Account> {
    load_from(&file()?)
}

pub fn save(account: &Account) -> std::io::Result<()> {
    save_to(&file().ok_or_else(|| std::io::Error::other("no settings folder"))?, account)
}

/// Deletes the key and the list it fetched.
pub fn forget() -> std::io::Result<()> {
    super::forget_cache();
    match file().map(std::fs::remove_file) {
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub(crate) fn load_from(path: &Path) -> Option<Account> {
    let account: Account = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (!account.token.trim().is_empty() && !account.site.is_empty()).then_some(account)
}

pub(crate) fn save_to(path: &Path, account: &Account) -> std::io::Result<()> {
    write_private(path, &serde_json::to_vec_pretty(account).map_err(std::io::Error::other)?)
}

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Deletes the private file at `path`, never while it is being written.
pub(crate) fn remove_private(path: &Path) -> std::io::Result<()> {
    let _one_at_a_time = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes `bytes` to `path` in one step, readable only by this user; a half-written file never takes its place.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _one_at_a_time = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_file_name(format!(".{}.tmp", path.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options.open(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
