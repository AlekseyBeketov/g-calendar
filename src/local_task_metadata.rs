//! Account-scoped local task metadata from the former Swift application.
//!
//! This data is private to the local app: it is never part of Google Tasks
//! requests. The profile namespace is part of every in-memory identity and
//! the file path so equal task IDs from different accounts cannot collide.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

/// A profile-aware task key for local metadata.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct LocalTaskMetadataIdentity {
    profile_namespace: String,
    task_id: String,
}

impl LocalTaskMetadataIdentity {
    pub fn new(
        profile_namespace: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Result<Self, LocalTaskMetadataError> {
        let profile_namespace = profile_namespace.into();
        let task_id = task_id.into();
        if !is_profile_namespace(&profile_namespace) || task_id.is_empty() {
            return Err(LocalTaskMetadataError);
        }
        Ok(Self {
            profile_namespace,
            task_id,
        })
    }

    pub fn legacy_task_id(&self) -> &str {
        &self.task_id
    }

    fn task_id(&self) -> &str {
        &self.task_id
    }

    fn profile_namespace(&self) -> &str {
        &self.profile_namespace
    }
}

impl fmt::Debug for LocalTaskMetadataIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalTaskMetadataIdentity")
            .field("profile_namespace", &"[REDACTED]")
            .field("task_id", &"[REDACTED]")
            .finish()
    }
}

/// A durable, profile-scoped cleanup marker for a Google-verified task move.
/// The marker survives app restart until the old notification is canceled.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LocalTaskMetadataMigration {
    source: LocalTaskMetadataIdentity,
    destination: LocalTaskMetadataIdentity,
}

impl LocalTaskMetadataMigration {
    pub fn new(
        source: LocalTaskMetadataIdentity,
        destination: LocalTaskMetadataIdentity,
    ) -> Result<Self, LocalTaskMetadataError> {
        if source.profile_namespace() != destination.profile_namespace() || source == destination {
            return Err(LocalTaskMetadataError);
        }
        Ok(Self {
            source,
            destination,
        })
    }

    pub fn source(&self) -> &LocalTaskMetadataIdentity {
        &self.source
    }

    pub fn destination(&self) -> &LocalTaskMetadataIdentity {
        &self.destination
    }
}

/// The legacy Codable fields are retained for JSON compatibility.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTaskMetadata {
    #[serde(
        rename = "reminderAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reminder_at: Option<DateTime<Utc>>,
    pub favorite: bool,
}

impl fmt::Debug for LocalTaskMetadata {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalTaskMetadata")
            .field("has_reminder", &self.reminder_at.is_some())
            .field("favorite", &self.favorite)
            .finish()
    }
}

/// Safe error boundary; local paths and persisted values are not exposed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalTaskMetadataError;

impl fmt::Display for LocalTaskMetadataError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("local task metadata persistence failure")
    }
}

impl std::error::Error for LocalTaskMetadataError {}

pub trait LocalTaskMetadataStoring: Send + Sync {
    fn metadata(
        &self,
        identity: &LocalTaskMetadataIdentity,
    ) -> Result<LocalTaskMetadata, LocalTaskMetadataError>;
    fn reminder_task_ids(
        &self,
        profile_namespace: &str,
    ) -> Result<HashSet<LocalTaskMetadataIdentity>, LocalTaskMetadataError>;
    fn set(
        &self,
        identity: &LocalTaskMetadataIdentity,
        metadata: LocalTaskMetadata,
    ) -> Result<(), LocalTaskMetadataError>;
    fn remove(&self, identity: &LocalTaskMetadataIdentity) -> Result<(), LocalTaskMetadataError>;

    /// Records that Google exact-read verified a move and the destination
    /// metadata was prepared. This is called before the Google journal clears.
    fn record_verified_migration(
        &self,
        _migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        Err(LocalTaskMetadataError)
    }

    /// Returns only cleanup markers owned by this profile. Callers must still
    /// cancel the old notification before finishing the migration.
    fn pending_verified_migrations(
        &self,
        _profile_namespace: &str,
    ) -> Result<Vec<LocalTaskMetadataMigration>, LocalTaskMetadataError> {
        Err(LocalTaskMetadataError)
    }

    /// Removes the source metadata and cleanup marker after notification
    /// cancellation succeeded. A retry is safe if a file write is interrupted.
    fn finish_verified_migration(
        &self,
        migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        self.remove(migration.source())
    }

    /// Persists merged metadata on the destination before a task move is fully
    /// finalized. Keep the source entry until its old reminder is canceled so
    /// a retry or restart can still reconcile it.
    fn prepare_migration(
        &self,
        source: &LocalTaskMetadataIdentity,
        destination: &LocalTaskMetadataIdentity,
    ) -> Result<(), LocalTaskMetadataError> {
        if source.profile_namespace() != destination.profile_namespace() {
            return Err(LocalTaskMetadataError);
        }
        if source == destination {
            return Ok(());
        }
        let source_metadata = self.metadata(source)?;
        let destination_metadata = self.metadata(destination)?;
        self.set(
            destination,
            LocalTaskMetadata {
                reminder_at: destination_metadata
                    .reminder_at
                    .or(source_metadata.reminder_at),
                favorite: destination_metadata.favorite || source_metadata.favorite,
            },
        )
    }
}

/// In-memory metadata store keyed by profile and task ID.
#[derive(Default)]
pub struct MemoryLocalTaskMetadataStore {
    values: Mutex<MemoryMetadataState>,
}

#[derive(Default)]
struct MemoryMetadataState {
    values: HashMap<LocalTaskMetadataIdentity, LocalTaskMetadata>,
    migrations: HashSet<LocalTaskMetadataMigration>,
}

impl LocalTaskMetadataStoring for MemoryLocalTaskMetadataStore {
    fn metadata(
        &self,
        identity: &LocalTaskMetadataIdentity,
    ) -> Result<LocalTaskMetadata, LocalTaskMetadataError> {
        Ok(lock_unpoisoned(&self.values)
            .values
            .get(identity)
            .cloned()
            .unwrap_or_default())
    }

    fn reminder_task_ids(
        &self,
        profile_namespace: &str,
    ) -> Result<HashSet<LocalTaskMetadataIdentity>, LocalTaskMetadataError> {
        validate_profile_namespace(profile_namespace)?;
        Ok(lock_unpoisoned(&self.values)
            .values
            .iter()
            .filter(|(identity, metadata)| {
                identity.profile_namespace() == profile_namespace && metadata.reminder_at.is_some()
            })
            .map(|(identity, _)| identity.clone())
            .collect())
    }

    fn set(
        &self,
        identity: &LocalTaskMetadataIdentity,
        metadata: LocalTaskMetadata,
    ) -> Result<(), LocalTaskMetadataError> {
        lock_unpoisoned(&self.values)
            .values
            .insert(identity.clone(), metadata);
        Ok(())
    }

    fn remove(&self, identity: &LocalTaskMetadataIdentity) -> Result<(), LocalTaskMetadataError> {
        lock_unpoisoned(&self.values).values.remove(identity);
        Ok(())
    }

    fn record_verified_migration(
        &self,
        migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        let mut state = lock_unpoisoned(&self.values);
        if migration.source.profile_namespace() != migration.destination.profile_namespace() {
            return Err(LocalTaskMetadataError);
        }
        state.migrations.insert(migration.clone());
        Ok(())
    }

    fn pending_verified_migrations(
        &self,
        profile_namespace: &str,
    ) -> Result<Vec<LocalTaskMetadataMigration>, LocalTaskMetadataError> {
        validate_profile_namespace(profile_namespace)?;
        Ok(lock_unpoisoned(&self.values)
            .migrations
            .iter()
            .filter(|migration| migration.source.profile_namespace() == profile_namespace)
            .cloned()
            .collect())
    }

    fn finish_verified_migration(
        &self,
        migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        let mut state = lock_unpoisoned(&self.values);
        state.values.remove(migration.source());
        state.migrations.remove(migration);
        Ok(())
    }
}

/// Atomic JSON store for one Google REST profile.
pub struct FileLocalTaskMetadataStore {
    profile_namespace: String,
    path: PathBuf,
    migration_path: PathBuf,
    state: Mutex<FileMetadataState>,
}

struct FileMetadataState {
    values: HashMap<String, LocalTaskMetadata>,
    migrations: HashSet<LocalTaskMetadataMigration>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedMigration {
    source_task_id: String,
    destination_task_id: String,
}

impl FileLocalTaskMetadataStore {
    /// Resolves `~/Library/Application Support/g-calendar-rust/rest/<profile>/local-task-metadata.json`.
    pub fn application_rest_profile(
        profile_namespace: &str,
    ) -> Result<Self, LocalTaskMetadataError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(LocalTaskMetadataError)?;
        Self::under_application_support(&home, profile_namespace)
    }

    /// Loads this Rust app’s isolated gws metadata, keeping the legacy Swift file untouched.
    pub fn application_gws_profile(
        profile_namespace: &str,
    ) -> Result<Self, LocalTaskMetadataError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(LocalTaskMetadataError)?;
        Self::at_path(
            profile_namespace,
            crate::runtime_paths::rust_support_root(&home)
                .join("gws")
                .join(profile_namespace)
                .join("local-task-metadata.json"),
        )
    }

    fn under_application_support(
        home: &Path,
        profile_namespace: &str,
    ) -> Result<Self, LocalTaskMetadataError> {
        validate_profile_namespace(profile_namespace)?;
        if !home.is_absolute() {
            return Err(LocalTaskMetadataError);
        }
        let path = crate::runtime_paths::rust_support_root(home)
            .join("rest")
            .join(profile_namespace)
            .join("local-task-metadata.json");
        Self::at_path(profile_namespace, path)
    }

    pub fn at_path(
        profile_namespace: &str,
        path: impl Into<PathBuf>,
    ) -> Result<Self, LocalTaskMetadataError> {
        validate_profile_namespace(profile_namespace)?;
        let path = path.into();
        let values = fs::read(&path)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<HashMap<String, LocalTaskMetadata>>(&bytes).ok()
            })
            .unwrap_or_default();
        let migration_path = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("local-task-metadata-moves.json");
        let migrations = fs::read(&migration_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<PersistedMigration>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|record| {
                LocalTaskMetadataMigration::new(
                    LocalTaskMetadataIdentity::new(
                        profile_namespace.to_owned(),
                        record.source_task_id,
                    )
                    .ok()?,
                    LocalTaskMetadataIdentity::new(
                        profile_namespace.to_owned(),
                        record.destination_task_id,
                    )
                    .ok()?,
                )
                .ok()
            })
            .collect();
        Ok(Self {
            profile_namespace: profile_namespace.to_owned(),
            path,
            migration_path,
            state: Mutex::new(FileMetadataState { values, migrations }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn validate_identity(
        &self,
        identity: &LocalTaskMetadataIdentity,
    ) -> Result<(), LocalTaskMetadataError> {
        if identity.profile_namespace() == self.profile_namespace {
            Ok(())
        } else {
            Err(LocalTaskMetadataError)
        }
    }
}

impl LocalTaskMetadataStoring for FileLocalTaskMetadataStore {
    fn metadata(
        &self,
        identity: &LocalTaskMetadataIdentity,
    ) -> Result<LocalTaskMetadata, LocalTaskMetadataError> {
        self.validate_identity(identity)?;
        Ok(lock_unpoisoned(&self.state)
            .values
            .get(identity.task_id())
            .cloned()
            .unwrap_or_default())
    }

    fn reminder_task_ids(
        &self,
        profile_namespace: &str,
    ) -> Result<HashSet<LocalTaskMetadataIdentity>, LocalTaskMetadataError> {
        if profile_namespace != self.profile_namespace {
            return Err(LocalTaskMetadataError);
        }
        lock_unpoisoned(&self.state)
            .values
            .iter()
            .filter(|(_, metadata)| metadata.reminder_at.is_some())
            .map(|(task_id, _)| {
                LocalTaskMetadataIdentity::new(self.profile_namespace.clone(), task_id.clone())
            })
            .collect()
    }

    fn set(
        &self,
        identity: &LocalTaskMetadataIdentity,
        metadata: LocalTaskMetadata,
    ) -> Result<(), LocalTaskMetadataError> {
        self.validate_identity(identity)?;
        let mut state = lock_unpoisoned(&self.state);
        let mut updated = state.values.clone();
        updated.insert(identity.task_id().to_owned(), metadata);
        self.persist(&updated)?;
        state.values = updated;
        Ok(())
    }

    fn remove(&self, identity: &LocalTaskMetadataIdentity) -> Result<(), LocalTaskMetadataError> {
        self.validate_identity(identity)?;
        let mut state = lock_unpoisoned(&self.state);
        let mut updated = state.values.clone();
        updated.remove(identity.task_id());
        self.persist(&updated)?;
        state.values = updated;
        Ok(())
    }

    fn record_verified_migration(
        &self,
        migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        self.validate_identity(migration.source())?;
        self.validate_identity(migration.destination())?;
        let mut state = lock_unpoisoned(&self.state);
        let mut updated = state.migrations.clone();
        updated.insert(migration.clone());
        self.persist_migrations(&updated)?;
        state.migrations = updated;
        Ok(())
    }

    fn pending_verified_migrations(
        &self,
        profile_namespace: &str,
    ) -> Result<Vec<LocalTaskMetadataMigration>, LocalTaskMetadataError> {
        if profile_namespace != self.profile_namespace {
            return Err(LocalTaskMetadataError);
        }
        Ok(lock_unpoisoned(&self.state)
            .migrations
            .iter()
            .cloned()
            .collect())
    }

    fn finish_verified_migration(
        &self,
        migration: &LocalTaskMetadataMigration,
    ) -> Result<(), LocalTaskMetadataError> {
        self.validate_identity(migration.source())?;
        self.validate_identity(migration.destination())?;
        let mut state = lock_unpoisoned(&self.state);
        let mut values = state.values.clone();
        values.remove(migration.source().task_id());
        self.persist(&values)?;
        state.values = values;

        let mut migrations = state.migrations.clone();
        migrations.remove(migration);
        self.persist_migrations(&migrations)?;
        state.migrations = migrations;
        Ok(())
    }
}

impl FileLocalTaskMetadataStore {
    fn persist(
        &self,
        values: &HashMap<String, LocalTaskMetadata>,
    ) -> Result<(), LocalTaskMetadataError> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|_| LocalTaskMetadataError)?;
        let bytes = serde_json::to_vec(values).map_err(|_| LocalTaskMetadataError)?;
        let temporary = temporary_path(&self.path);
        let result = write_then_replace(&temporary, &self.path, &bytes);
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|_| LocalTaskMetadataError)
    }

    fn persist_migrations(
        &self,
        migrations: &HashSet<LocalTaskMetadataMigration>,
    ) -> Result<(), LocalTaskMetadataError> {
        let mut records = migrations
            .iter()
            .map(|migration| PersistedMigration {
                source_task_id: migration.source().task_id().to_owned(),
                destination_task_id: migration.destination().task_id().to_owned(),
            })
            .collect::<Vec<_>>();
        records.sort_by(|left, right| {
            left.source_task_id
                .cmp(&right.source_task_id)
                .then_with(|| left.destination_task_id.cmp(&right.destination_task_id))
        });
        let bytes = serde_json::to_vec(&records).map_err(|_| LocalTaskMetadataError)?;
        let parent = self
            .migration_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|_| LocalTaskMetadataError)?;
        let temporary = temporary_path(&self.migration_path);
        let result = write_then_replace(&temporary, &self.migration_path, &bytes);
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result.map_err(|_| LocalTaskMetadataError)
    }
}

fn validate_profile_namespace(value: &str) -> Result<(), LocalTaskMetadataError> {
    if is_profile_namespace(value) {
        Ok(())
    } else {
        Err(LocalTaskMetadataError)
    }
}

fn is_profile_namespace(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn temporary_path(destination: &Path) -> PathBuf {
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence))
}

fn write_then_replace(temporary: &Path, destination: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(temporary, destination)
}

fn lock_unpoisoned<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::{
        FileLocalTaskMetadataStore, LocalTaskMetadata, LocalTaskMetadataIdentity,
        LocalTaskMetadataMigration, LocalTaskMetadataStoring, MemoryLocalTaskMetadataStore,
    };
    use chrono::{DateTime, Utc};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn profile(value: char) -> String {
        std::iter::repeat_n(value, 64).collect()
    }

    fn test_directory(label: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "g-calendar-local-task-metadata-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn application_path_is_rest_profile_scoped_and_uses_legacy_filename() {
        let home = PathBuf::from("/users/tester");
        let identity = profile('a');
        let store =
            FileLocalTaskMetadataStore::under_application_support(&home, &identity).unwrap();
        assert_eq!(
            store.path(),
            crate::runtime_paths::rust_support_root(&home)
                .join("rest")
                .join(identity)
                .join("local-task-metadata.json")
        );
        assert!(
            FileLocalTaskMetadataStore::under_application_support(
                PathBuf::from("relative-home").as_path(),
                &profile('a')
            )
            .is_err()
        );
    }

    #[test]
    fn legacy_swift_json_decodes_and_new_empty_optional_is_omitted() {
        let decoded: LocalTaskMetadata =
            serde_json::from_str(r#"{"reminderAt":"2026-12-12T10:15:30Z","favorite":true}"#)
                .unwrap();
        assert_eq!(
            decoded.reminder_at.unwrap().to_rfc3339(),
            "2026-12-12T10:15:30+00:00"
        );
        assert!(decoded.favorite);

        let omitted: LocalTaskMetadata = serde_json::from_str(r#"{"favorite":false}"#).unwrap();
        assert_eq!(omitted, LocalTaskMetadata::default());
        let nullable: LocalTaskMetadata =
            serde_json::from_str(r#"{"reminderAt":null,"favorite":false}"#).unwrap();
        assert_eq!(nullable, LocalTaskMetadata::default());
        assert!(serde_json::from_str::<LocalTaskMetadata>(r#"{"reminderAt":null}"#).is_err());

        let encoded = serde_json::to_value(LocalTaskMetadata::default()).unwrap();
        assert_eq!(encoded, serde_json::json!({"favorite":false}));
    }

    #[test]
    fn memory_store_keeps_same_task_id_separate_between_profiles() {
        let store = MemoryLocalTaskMetadataStore::default();
        let first = LocalTaskMetadataIdentity::new(profile('a'), "same-task").unwrap();
        let second = LocalTaskMetadataIdentity::new(profile('b'), "same-task").unwrap();
        store
            .set(
                &first,
                LocalTaskMetadata {
                    reminder_at: None,
                    favorite: true,
                },
            )
            .unwrap();
        assert!(store.metadata(&first).unwrap().favorite);
        assert!(!store.metadata(&second).unwrap().favorite);
        assert!(store.reminder_task_ids(&profile('b')).unwrap().is_empty());
    }

    #[test]
    fn file_store_round_trips_metadata_and_rejects_another_profile() {
        let directory = test_directory("round-trip");
        let identity = profile('c');
        let store = FileLocalTaskMetadataStore::at_path(
            &identity,
            directory.join("local-task-metadata.json"),
        )
        .unwrap();
        let task = LocalTaskMetadataIdentity::new(identity.clone(), "task-1").unwrap();
        let reminder_at: DateTime<Utc> = "2026-12-12T10:15:30Z".parse().unwrap();
        store
            .set(
                &task,
                LocalTaskMetadata {
                    reminder_at: Some(reminder_at),
                    favorite: true,
                },
            )
            .unwrap();
        assert_eq!(
            store.metadata(&task).unwrap().reminder_at,
            Some(reminder_at)
        );
        assert_eq!(
            store.reminder_task_ids(&identity).unwrap(),
            [task.clone()].into()
        );

        let other_profile = LocalTaskMetadataIdentity::new(profile('d'), "task-1").unwrap();
        assert!(store.metadata(&other_profile).is_err());
        assert!(store.remove(&other_profile).is_err());

        let reopened = FileLocalTaskMetadataStore::at_path(
            &identity,
            directory.join("local-task-metadata.json"),
        )
        .unwrap();
        assert!(reopened.metadata(&task).unwrap().favorite);
    }

    #[test]
    fn missing_or_corrupt_file_does_not_get_overwritten_on_read() {
        let directory = test_directory("corrupt");
        let path = directory.join("local-task-metadata.json");
        fs::write(&path, b"not json").unwrap();
        let store = FileLocalTaskMetadataStore::at_path(&profile('e'), &path).unwrap();
        let task = LocalTaskMetadataIdentity::new(profile('e'), "task-1").unwrap();
        assert_eq!(store.metadata(&task).unwrap(), LocalTaskMetadata::default());
        assert_eq!(fs::read(&path).unwrap(), b"not json");

        store
            .set(
                &task,
                LocalTaskMetadata {
                    reminder_at: None,
                    favorite: true,
                },
            )
            .unwrap();
        let loaded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded["task-1"], serde_json::json!({"favorite":true}));
    }

    #[test]
    fn prepare_migration_merges_metadata_without_removing_source() {
        let store = MemoryLocalTaskMetadataStore::default();
        let identity = profile('f');
        let source = LocalTaskMetadataIdentity::new(identity.clone(), "source").unwrap();
        let destination = LocalTaskMetadataIdentity::new(identity.clone(), "destination").unwrap();
        let source_reminder: DateTime<Utc> = "2026-12-13T10:00:00Z".parse().unwrap();
        let destination_reminder: DateTime<Utc> = "2026-12-14T11:00:00Z".parse().unwrap();
        store
            .set(
                &source,
                LocalTaskMetadata {
                    reminder_at: Some(source_reminder),
                    favorite: true,
                },
            )
            .unwrap();
        store
            .set(
                &destination,
                LocalTaskMetadata {
                    reminder_at: Some(destination_reminder),
                    favorite: false,
                },
            )
            .unwrap();

        store.prepare_migration(&source, &destination).unwrap();

        assert_eq!(
            store.metadata(&destination).unwrap(),
            LocalTaskMetadata {
                reminder_at: Some(destination_reminder),
                favorite: true,
            }
        );
        assert_eq!(
            store.metadata(&source).unwrap(),
            LocalTaskMetadata {
                reminder_at: Some(source_reminder),
                favorite: true,
            }
        );
    }

    #[test]
    fn prepare_migration_uses_source_values_when_destination_is_empty() {
        let store = MemoryLocalTaskMetadataStore::default();
        let identity = profile('a');
        let source = LocalTaskMetadataIdentity::new(identity.clone(), "source").unwrap();
        let destination = LocalTaskMetadataIdentity::new(identity.clone(), "destination").unwrap();
        let reminder: DateTime<Utc> = "2026-12-13T10:00:00Z".parse().unwrap();
        store
            .set(
                &source,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();

        store.prepare_migration(&source, &destination).unwrap();

        assert_eq!(
            store.metadata(&destination).unwrap(),
            LocalTaskMetadata {
                reminder_at: Some(reminder),
                favorite: true,
            }
        );
    }

    #[test]
    fn prepare_migration_rejects_cross_profile_copy() {
        let store = MemoryLocalTaskMetadataStore::default();
        let source = LocalTaskMetadataIdentity::new(profile('b'), "task").unwrap();
        let destination = LocalTaskMetadataIdentity::new(profile('c'), "task").unwrap();
        assert!(store.prepare_migration(&source, &destination).is_err());
        assert_eq!(
            store.metadata(&destination).unwrap(),
            LocalTaskMetadata::default()
        );
    }

    #[test]
    fn verified_move_cleanup_marker_survives_restart_and_is_profile_scoped() {
        let directory = test_directory("move-recovery");
        let profile_a = profile('a');
        let profile_b = profile('b');
        let path_a = directory.join("profile-a/local-task-metadata.json");
        let path_b = directory.join("profile-b/local-task-metadata.json");
        let source = LocalTaskMetadataIdentity::new(profile_a.clone(), "old-task").unwrap();
        let destination = LocalTaskMetadataIdentity::new(profile_a.clone(), "new-task").unwrap();
        let migration =
            LocalTaskMetadataMigration::new(source.clone(), destination.clone()).unwrap();
        let reminder: DateTime<Utc> = "2026-12-13T10:00:00Z".parse().unwrap();

        let store_a = FileLocalTaskMetadataStore::at_path(&profile_a, &path_a).unwrap();
        store_a
            .set(
                &source,
                LocalTaskMetadata {
                    reminder_at: Some(reminder),
                    favorite: true,
                },
            )
            .unwrap();
        store_a.prepare_migration(&source, &destination).unwrap();
        store_a.record_verified_migration(&migration).unwrap();

        let reopened_a = FileLocalTaskMetadataStore::at_path(&profile_a, &path_a).unwrap();
        let pending_migrations = reopened_a.pending_verified_migrations(&profile_a).unwrap();
        assert_eq!(pending_migrations.len(), 1);
        assert_eq!(pending_migrations.first(), Some(&migration));
        assert_eq!(
            reopened_a.metadata(&source).unwrap().reminder_at,
            Some(reminder)
        );
        assert!(reopened_a.metadata(&destination).unwrap().favorite);

        let store_b = FileLocalTaskMetadataStore::at_path(&profile_b, &path_b).unwrap();
        assert!(
            store_b
                .pending_verified_migrations(&profile_b)
                .unwrap()
                .is_empty()
        );

        reopened_a.finish_verified_migration(&migration).unwrap();
        let reopened_after_finish =
            FileLocalTaskMetadataStore::at_path(&profile_a, &path_a).unwrap();
        assert!(
            reopened_after_finish
                .pending_verified_migrations(&profile_a)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reopened_after_finish.metadata(&source).unwrap(),
            LocalTaskMetadata::default()
        );
        assert!(
            reopened_after_finish
                .metadata(&destination)
                .unwrap()
                .favorite
        );
    }
}
