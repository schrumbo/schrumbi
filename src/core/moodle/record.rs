//! What was already loaded from Moodle, and where to. Kept per computer user outside the study folder.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use super::RemoteFile;

/// One file loaded from Moodle, or put aside by the user.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Got {
    /// Moodle's change time of the version that was loaded.
    pub modified: i64,
    pub size: u64,
    /// Where it landed; empty for a file put aside without loading.
    pub path: PathBuf,
    pub at: i64,
    /// Put aside by the user instead of loaded.
    pub hidden: bool,
}

/// Where a file Moodle offers stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    New,
    /// Loaded before, and Moodle has a newer version now.
    Newer,
    Got,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub files: BTreeMap<String, Got>,
}

impl Record {
    /// `present` says the same file, by name and size, already lies where it would go.
    pub fn seen(&self, key: &str, file: &RemoteFile, present: bool) -> Seen {
        match self.files.get(key) {
            Some(g) if !g.hidden && file.modified > g.modified => Seen::Newer,
            Some(_) => Seen::Got,
            None if present => Seen::Got,
            None => Seen::New,
        }
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Counts changes, so a view rebuilds only when the record changed.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

static RECORD: LazyLock<Mutex<Record>> = LazyLock::new(|| Mutex::new(file().map(|p| load_from(&p)).unwrap_or_default()));

fn file() -> Option<PathBuf> {
    super::super::prefs::config_dir().map(|d| d.join("moodle-geladen.json"))
}

pub(crate) fn load_from(path: &Path) -> Record {
    let Ok(bytes) = std::fs::read(path) else { return Record::default() };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        let _ = std::fs::copy(path, path.with_extension("defekt.json"));
        Record::default()
    })
}

/// Reads the record without copying it.
pub fn with<R>(f: impl FnOnce(&Record) -> R) -> R {
    f(&RECORD.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Sets each entry (`None` removes it) and returns what stood there before, so undo can put it back.
pub fn put(entries: Vec<(String, Option<Got>)>) -> Vec<(String, Option<Got>)> {
    let mut record = RECORD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = entries
        .into_iter()
        .map(|(key, got)| {
            let old = match got {
                Some(g) => record.files.insert(key.clone(), g),
                None => record.files.remove(&key),
            };
            (key, old)
        })
        .collect();
    save(&record);
    before
}

/// Follows files the user moved or renamed inside Schrumbi, so "Öffnen" still finds them.
pub fn moved(from: &Path, to: &Path) {
    let mut record = RECORD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut changed = false;
    for got in record.files.values_mut() {
        if let Ok(rest) = got.path.strip_prefix(from) {
            got.path = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            changed = true;
        }
    }
    if changed {
        save(&record);
    }
}

static WRITER: Mutex<()> = Mutex::new(());
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Writes what is still waiting for the background writer; called when the app quits.
pub fn flush() {
    let _turn = WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let generation = GENERATION.load(Ordering::Relaxed);
    if WRITTEN.load(Ordering::Relaxed) == generation {
        return;
    }
    let bytes = serde_json::to_vec(&*RECORD.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    if let (Some(path), Ok(bytes)) = (file(), bytes) {
        let _ = path.parent().map(std::fs::create_dir_all);
        if super::super::note_buffer::write_atomic(&path, &bytes).is_ok() {
            WRITTEN.store(generation, Ordering::Relaxed);
        }
    }
}

fn save(record: &Record) {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let (Some(path), Ok(bytes)) = (file(), serde_json::to_vec(record)) else { return };
    std::thread::spawn(move || {
        let _turn = WRITER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if GENERATION.load(Ordering::Relaxed) != generation {
            return;
        }
        let _ = path.parent().map(std::fs::create_dir_all);
        if super::super::note_buffer::write_atomic(&path, &bytes).is_ok() {
            WRITTEN.store(generation, Ordering::Relaxed);
        }
    });
}
