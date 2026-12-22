//! Thread-safe snapshot stores backed by memory or an atomic JSON file.
//!
//! Workspace snapshots contain calendar/task data only. Credentials and other
//! secrets are owned by separate stores and never serialized here.

use crate::workspace_snapshot::WorkspaceSnapshot;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

pub trait SnapshotStoring: Send + Sync {
    fn load(&self) -> Option<WorkspaceSnapshot>;
    fn commit(&self, snapshot: &WorkspaceSnapshot) -> Result<(), SnapshotStoreError>;
}

/// Safe error boundary for cache persistence. The path and serialized data are
/// deliberately excluded from its display text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotStoreError;

impl std::fmt::Display for SnapshotStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("snapshot cache failure")
    }
}

impl std::error::Error for SnapshotStoreError {}

#[derive(Default)]
pub struct MemorySnapshotStore {
    value: Mutex<Option<WorkspaceSnapshot>>,
}

impl MemorySnapshotStore {
    pub fn new(initial: Option<WorkspaceSnapshot>) -> Self {
        Self {
            value: Mutex::new(initial),
        }
    }
}

impl SnapshotStoring for MemorySnapshotStore {
    fn load(&self) -> Option<WorkspaceSnapshot> {
        lock_unpoisoned(&self.value).clone()
    }

    fn commit(&self, snapshot: &WorkspaceSnapshot) -> Result<(), SnapshotStoreError> {
        *lock_unpoisoned(&self.value) = Some(snapshot.clone());
        Ok(())
    }
}

pub struct FileSnapshotStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSnapshotStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Resolves the isolated Rust macOS Application Support location: `~/Library/Application Support/g-calendar-rust/snapshot.json`.
    pub fn application_default() -> Result<Self, SnapshotStoreError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(SnapshotStoreError)?;
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(&home).join("snapshot.json"),
        ))
    }

    /// Resolves the Google REST snapshot location for one account namespace,
    /// under the Rust application’s `Application Support/g-calendar-rust/rest/<id>`
    /// profile directory. Unconfigured data stays in an isolated `setup` path.
    pub fn application_rest_profile(identity: Option<&str>) -> Result<Self, SnapshotStoreError> {
        let profile = match identity {
            Some(identity) if is_account_namespace(identity) => identity,
            Some(_) => return Err(SnapshotStoreError),
            None => "setup",
        };
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(SnapshotStoreError)?;
        Ok(Self::new(
            crate::runtime_paths::rust_support_root(&home)
                .join("rest")
                .join(profile)
                .join("snapshot.json"),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn is_account_namespace(identity: &str) -> bool {
    identity.len() == 64
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl SnapshotStoring for FileSnapshotStore {
    fn load(&self) -> Option<WorkspaceSnapshot> {
        let _guard = lock_unpoisoned(&self.lock);
        let data = fs::read(&self.path).ok()?;
        serde_json::from_slice(&data).ok()
    }

    fn commit(&self, snapshot: &WorkspaceSnapshot) -> Result<(), SnapshotStoreError> {
        let _guard = lock_unpoisoned(&self.lock);
        let directory = parent_directory(&self.path);
        fs::create_dir_all(directory).map_err(|_| SnapshotStoreError)?;

        // serde_json's default object map is key-sorted, matching the existing
        // JSONEncoder sortedKeys output. Snapshot date adapters emit ISO-8601.
        let value = serde_json::to_value(snapshot).map_err(|_| SnapshotStoreError)?;
        let data = serde_json::to_vec(&value).map_err(|_| SnapshotStoreError)?;
        let temporary_path = sibling_temporary_path(&self.path);
        let write_result = write_then_replace(&temporary_path, &self.path, &data);
        if write_result.is_err() {
            let _ = fs::remove_file(&temporary_path);
        }
        write_result.map_err(|_| SnapshotStoreError)
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sibling_temporary_path(destination: &Path) -> PathBuf {
    let parent = parent_directory(destination);
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence))
}

fn write_then_replace(temporary: &Path, destination: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    file.write_all(data)?;
    drop(file);
    fs::rename(temporary, destination)
}

fn lock_unpoisoned<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{FileSnapshotStore, MemorySnapshotStore, SnapshotStoring, is_account_namespace};
    use crate::workspace_snapshot::WorkspaceSnapshot;
    use chrono::{DateTime, Utc};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn date(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn temporary_directory() -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "g-calendar-snapshot-store-{}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn memory_store_loads_and_replaces_typed_snapshots() {
        let store = MemorySnapshotStore::new(None);
        assert!(store.load().is_none());

        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.fetched_at = date("2026-03-19T13:07:45Z");
        store.commit(&snapshot).unwrap();
        assert_eq!(store.load(), Some(snapshot.clone()));

        snapshot.fetched_at = date("2026-03-20T13:07:45Z");
        store.commit(&snapshot).unwrap();
        assert_eq!(store.load(), Some(snapshot));
    }

    #[test]
    fn file_store_creates_parent_and_round_trips_swift_iso8601_json() {
        let directory = temporary_directory();
        let file_path = directory.join("nested").join("snapshot.json");
        let store = FileSnapshotStore::new(&file_path);
        let mut snapshot = WorkspaceSnapshot::empty();
        snapshot.fetched_at = date("2026-03-19T13:07:45Z");

        store.commit(&snapshot).unwrap();

        let bytes = fs::read(&file_path).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["fetchedAt"], "2026-03-19T13:07:45Z");
        assert!(json.get("calendarCoverage").is_none());
        assert!(json.get("accessToken").is_none());
        assert_eq!(store.load(), Some(snapshot));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_and_malformed_files_load_as_absent_snapshots() {
        let directory = temporary_directory();
        let file_path = directory.join("snapshot.json");
        let store = FileSnapshotStore::new(&file_path);
        assert!(store.load().is_none());

        fs::create_dir_all(&directory).unwrap();
        fs::write(&file_path, b"{not-json").unwrap();
        assert!(store.load().is_none());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn file_errors_are_typed_without_disclosing_the_path() {
        let directory = temporary_directory();
        fs::create_dir_all(&directory).unwrap();
        let blocking_file = directory.join("not-a-directory");
        fs::write(&blocking_file, b"fixture").unwrap();
        let store = FileSnapshotStore::new(blocking_file.join("snapshot.json"));

        let error = store.commit(&WorkspaceSnapshot::empty()).unwrap_err();
        let message = error.to_string();
        assert_eq!(message, "snapshot cache failure");
        assert!(!message.contains("not-a-directory"));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn account_profile_path_accepts_only_lowercase_sha256_namespaces() {
        assert!(is_account_namespace(
            "59b271ae1bbcb1d31d41929817f4b16fb439eb4f31520b5ad1d5ce98920a7138"
        ));
        assert!(!is_account_namespace("setup"));
        assert!(!is_account_namespace(&"A".repeat(64)));
        assert!(!is_account_namespace(&"../".repeat(22)));
    }
}
