//! Account-scoped local reminders attached to individual calendar events.
//!
//! The file format matches the previous Swift store: a dictionary keyed by a
//! length-prefixed composite event identity, with `Date` encoded as seconds
//! from Apple's reference epoch. Notification scheduling is kept outside this
//! persistence boundary.

use crate::domain::CalendarEventIdentity;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

const APPLE_REFERENCE_EPOCH_UNIX_SECONDS: f64 = 978_307_200.0;
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEventReminderRecord {
    pub identity: CalendarEventIdentity,
    #[serde(with = "apple_reference_date")]
    pub fire_date: DateTime<Utc>,
}

impl fmt::Debug for LocalEventReminderRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalEventReminderRecord")
            .field("identity", &"[REDACTED]")
            .field("fire_date", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalEventReminderError;

impl fmt::Display for LocalEventReminderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("local event reminder persistence failure")
    }
}

impl std::error::Error for LocalEventReminderError {}

pub trait LocalEventReminderStoring: Send + Sync {
    fn all(&self) -> Result<Vec<LocalEventReminderRecord>, LocalEventReminderError>;
    fn record(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<Option<LocalEventReminderRecord>, LocalEventReminderError>;
    fn set(
        &self,
        record: Option<LocalEventReminderRecord>,
        identity: &CalendarEventIdentity,
    ) -> Result<(), LocalEventReminderError>;
}

#[derive(Default)]
pub struct MemoryLocalEventReminderStore {
    values: Mutex<BTreeMap<String, LocalEventReminderRecord>>,
}

impl LocalEventReminderStoring for MemoryLocalEventReminderStore {
    fn all(&self) -> Result<Vec<LocalEventReminderRecord>, LocalEventReminderError> {
        Ok(lock_unpoisoned(&self.values).values().cloned().collect())
    }

    fn record(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<Option<LocalEventReminderRecord>, LocalEventReminderError> {
        let key = stable_key(identity)?;
        Ok(lock_unpoisoned(&self.values).get(&key).cloned())
    }

    fn set(
        &self,
        record: Option<LocalEventReminderRecord>,
        identity: &CalendarEventIdentity,
    ) -> Result<(), LocalEventReminderError> {
        let key = stable_key(identity)?;
        let mut values = lock_unpoisoned(&self.values);
        if let Some(record) = record {
            validate_record(&record, identity)?;
            values.insert(key, record);
        } else {
            values.remove(&key);
        }
        Ok(())
    }
}

/// Atomic JSON store for one Google REST profile.
pub struct FileLocalEventReminderStore {
    profile_namespace: String,
    path: PathBuf,
    values: Mutex<BTreeMap<String, LocalEventReminderRecord>>,
}

impl fmt::Debug for FileLocalEventReminderStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileLocalEventReminderStore")
            .field("profile_namespace", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl FileLocalEventReminderStore {
    pub fn application_rest_profile(
        profile_namespace: &str,
    ) -> Result<Self, LocalEventReminderError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(LocalEventReminderError)?;
        Self::under_application_support(&home, profile_namespace)
    }

    /// Loads this Rust app’s isolated gws event-reminder metadata.
    pub fn application_gws_profile(
        profile_namespace: &str,
    ) -> Result<Self, LocalEventReminderError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(LocalEventReminderError)?;
        Self::at_path(
            profile_namespace,
            crate::runtime_paths::rust_support_root(&home)
                .join("gws")
                .join(profile_namespace)
                .join("local-event-reminders.json"),
        )
    }

    fn under_application_support(
        home: &Path,
        profile_namespace: &str,
    ) -> Result<Self, LocalEventReminderError> {
        validate_profile_namespace(profile_namespace)?;
        if !home.is_absolute() {
            return Err(LocalEventReminderError);
        }
        Self::at_path(
            profile_namespace,
            crate::runtime_paths::rust_support_root(home)
                .join("rest")
                .join(profile_namespace)
                .join("local-event-reminders.json"),
        )
    }

    pub fn at_path(
        profile_namespace: &str,
        path: impl Into<PathBuf>,
    ) -> Result<Self, LocalEventReminderError> {
        validate_profile_namespace(profile_namespace)?;
        let path = path.into();
        let values = fs::read(&path)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<BTreeMap<String, LocalEventReminderRecord>>(&bytes).ok()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|(key, record)| stable_key(&record.identity).as_ref() == Ok(key))
            .collect();
        Ok(Self {
            profile_namespace: profile_namespace.to_owned(),
            path,
            values: Mutex::new(values),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn validate_identity(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<(), LocalEventReminderError> {
        validate_profile_namespace(&self.profile_namespace)?;
        stable_key(identity).map(|_| ())
    }

    fn persist(
        &self,
        values: &BTreeMap<String, LocalEventReminderRecord>,
    ) -> Result<(), LocalEventReminderError> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|_| LocalEventReminderError)?;
        let bytes = serde_json::to_vec(values).map_err(|_| LocalEventReminderError)?;
        let temporary = temporary_path(&self.path);
        let result = write_then_replace(&temporary, &self.path, &bytes);
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|_| LocalEventReminderError)
    }
}

impl LocalEventReminderStoring for FileLocalEventReminderStore {
    fn all(&self) -> Result<Vec<LocalEventReminderRecord>, LocalEventReminderError> {
        Ok(lock_unpoisoned(&self.values).values().cloned().collect())
    }

    fn record(
        &self,
        identity: &CalendarEventIdentity,
    ) -> Result<Option<LocalEventReminderRecord>, LocalEventReminderError> {
        self.validate_identity(identity)?;
        let key = stable_key(identity)?;
        Ok(lock_unpoisoned(&self.values).get(&key).cloned())
    }

    fn set(
        &self,
        record: Option<LocalEventReminderRecord>,
        identity: &CalendarEventIdentity,
    ) -> Result<(), LocalEventReminderError> {
        self.validate_identity(identity)?;
        let key = stable_key(identity)?;
        let mut values = lock_unpoisoned(&self.values);
        let mut updated = values.clone();
        if let Some(record) = record {
            validate_record(&record, identity)?;
            updated.insert(key, record);
        } else {
            updated.remove(&key);
        }
        self.persist(&updated)?;
        *values = updated;
        Ok(())
    }
}

fn validate_record(
    record: &LocalEventReminderRecord,
    identity: &CalendarEventIdentity,
) -> Result<(), LocalEventReminderError> {
    if &record.identity == identity {
        stable_key(identity).map(|_| ())
    } else {
        Err(LocalEventReminderError)
    }
}

fn stable_key(identity: &CalendarEventIdentity) -> Result<String, LocalEventReminderError> {
    if identity.calendar_id.is_empty()
        || identity.event_id.is_empty()
        || identity.calendar_id.len() > 4096
        || identity.event_id.len() > 4096
    {
        return Err(LocalEventReminderError);
    }
    Ok(format!(
        "{}:{}{}:{}",
        identity.calendar_id.len(),
        identity.calendar_id,
        identity.event_id.len(),
        identity.event_id
    ))
}

fn validate_profile_namespace(value: &str) -> Result<(), LocalEventReminderError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(LocalEventReminderError)
    }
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

mod apple_reference_date {
    use chrono::{DateTime, Utc};
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_json::Value;

    use super::APPLE_REFERENCE_EPOCH_UNIX_SECONDS;

    pub fn serialize<S>(date: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let unix_seconds =
            date.timestamp() as f64 + f64::from(date.timestamp_subsec_nanos()) / 1_000_000_000.0;
        serde_json::json!({
            "referenceSeconds": unix_seconds - APPLE_REFERENCE_EPOCH_UNIX_SECONDS
        })
        .serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let unix_seconds = match value {
            Value::Object(object) => object
                .get("referenceSeconds")
                .and_then(Value::as_f64)
                .map(|seconds| seconds + APPLE_REFERENCE_EPOCH_UNIX_SECONDS)
                .ok_or_else(|| D::Error::custom("invalid local event reminder date"))?,
            Value::Number(number) => number
                .as_f64()
                .ok_or_else(|| D::Error::custom("invalid local event reminder date"))?,
            Value::String(value) => {
                let date = DateTime::parse_from_rfc3339(&value)
                    .map(|date| date.with_timezone(&Utc))
                    .map_err(|_| D::Error::custom("invalid local event reminder date"))?;
                date.timestamp() as f64 + f64::from(date.timestamp_subsec_nanos()) / 1_000_000_000.0
            }
            _ => return Err(D::Error::custom("invalid local event reminder date")),
        };
        if !unix_seconds.is_finite() {
            return Err(D::Error::custom("invalid local event reminder date"));
        }
        let whole_seconds = unix_seconds.floor();
        let mut fractional_nanos = ((unix_seconds - whole_seconds) * 1_000_000_000.0).round();
        let mut whole_seconds = whole_seconds as i64;
        if fractional_nanos >= 1_000_000_000.0 {
            whole_seconds = whole_seconds
                .checked_add(1)
                .ok_or_else(|| D::Error::custom("invalid local event reminder date"))?;
            fractional_nanos = 0.0;
        }
        DateTime::from_timestamp(whole_seconds, fractional_nanos as u32)
            .ok_or_else(|| D::Error::custom("invalid local event reminder date"))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileLocalEventReminderStore, LocalEventReminderRecord, LocalEventReminderStoring,
        MemoryLocalEventReminderStore,
    };
    use crate::domain::CalendarEventIdentity;
    use chrono::{DateTime, Utc};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn profile(value: char) -> String {
        std::iter::repeat_n(value, 64).collect()
    }

    fn identity(calendar_id: &str, event_id: &str) -> CalendarEventIdentity {
        CalendarEventIdentity {
            calendar_id: calendar_id.to_owned(),
            event_id: event_id.to_owned(),
        }
    }

    fn record(identity: CalendarEventIdentity) -> LocalEventReminderRecord {
        LocalEventReminderRecord {
            identity,
            fire_date: DateTime::parse_from_rfc3339("2026-03-08T16:30:45.125Z")
                .unwrap()
                .with_timezone(&Utc),
        }
    }

    fn test_directory(label: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "g-calendar-local-event-reminders-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn application_path_is_rest_profile_scoped_and_uses_legacy_filename() {
        let home = PathBuf::from("/users/tester");
        let namespace = profile('a');
        let store =
            FileLocalEventReminderStore::under_application_support(&home, &namespace).unwrap();
        assert_eq!(
            store.path(),
            crate::runtime_paths::rust_support_root(&home)
                .join("rest")
                .join(namespace)
                .join("local-event-reminders.json")
        );
        assert!(
            FileLocalEventReminderStore::under_application_support(
                PathBuf::from("relative-home").as_path(),
                &profile('a')
            )
            .is_err()
        );
    }

    #[test]
    fn swift_reference_date_and_composite_event_key_round_trip() {
        let identity = identity("team: calendar", "event/1");
        let fixture = serde_json::json!({
            "14:team: calendar7:event/1": {
                "identity": {"calendarID":"team: calendar","eventID":"event/1"},
                "fireDate": {"referenceSeconds": 794_680_245.125}
            }
        });
        let path = test_directory("swift-format").join("local-event-reminders.json");
        fs::write(&path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let store = FileLocalEventReminderStore::at_path(&profile('b'), &path).unwrap();

        let loaded = store.record(&identity).unwrap().unwrap();
        assert_eq!(loaded.identity, identity);
        assert_eq!(
            loaded.fire_date.to_rfc3339(),
            "2026-03-08T16:30:45.125+00:00"
        );

        store.set(Some(loaded), &identity).unwrap();
        let bytes = fs::read(path).unwrap();
        let encoded: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            encoded["14:team: calendar7:event/1"]["fireDate"]["referenceSeconds"],
            794_680_245.125
        );
    }

    #[test]
    fn legacy_unix_and_iso_dates_are_read_but_new_writes_use_reference_seconds() {
        let identity = identity("primary", "event-1");
        let key = "7:primary7:event-1";
        for date in [
            serde_json::json!(1_772_987_445.125),
            serde_json::json!("2026-03-08T16:30:45.125Z"),
        ] {
            let directory = test_directory("legacy-date");
            let path = directory.join("local-event-reminders.json");
            fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                    key: {"identity":{"calendarID":"primary","eventID":"event-1"},"fireDate":date}
                }))
                .unwrap(),
            )
            .unwrap();
            let store = FileLocalEventReminderStore::at_path(&profile('c'), &path).unwrap();
            assert!(store.record(&identity).unwrap().is_some());
            store
                .set(Some(record(identity.clone())), &identity)
                .unwrap();
            let encoded: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert!(encoded[key]["fireDate"]["referenceSeconds"].is_number());
        }
    }

    #[test]
    fn composite_identity_keeps_same_event_id_in_distinct_calendars() {
        let store = MemoryLocalEventReminderStore::default();
        let first = identity("calendar-a", "same-id");
        let second = identity("calendar-b", "same-id");
        let first_record = record(first.clone());
        let second_record = record(second.clone());
        store.set(Some(first_record.clone()), &first).unwrap();
        store.set(Some(second_record.clone()), &second).unwrap();

        assert_eq!(store.record(&first).unwrap(), Some(first_record));
        assert_eq!(store.record(&second).unwrap(), Some(second_record));
        assert_eq!(store.all().unwrap().len(), 2);
        store.set(None, &first).unwrap();
        assert!(store.record(&first).unwrap().is_none());
        assert!(store.record(&second).unwrap().is_some());
    }

    #[test]
    fn file_store_reopens_atomic_updates_and_redacts_paths_from_errors() {
        let directory = test_directory("persistence");
        let path = directory.join("local-event-reminders.json");
        let identity = identity("primary", "event-1");
        let store = FileLocalEventReminderStore::at_path(&profile('d'), &path).unwrap();
        store
            .set(Some(record(identity.clone())), &identity)
            .unwrap();

        let reopened = FileLocalEventReminderStore::at_path(&profile('d'), &path).unwrap();
        assert!(reopened.record(&identity).unwrap().is_some());
        reopened.set(None, &identity).unwrap();
        let reopened_again = FileLocalEventReminderStore::at_path(&profile('d'), &path).unwrap();
        assert!(reopened_again.all().unwrap().is_empty());
        assert!(
            !format!("{}", super::LocalEventReminderError)
                .contains(path.to_string_lossy().as_ref())
        );
    }
}
