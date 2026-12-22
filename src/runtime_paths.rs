//! Separation between the installed Swift app and the independently testable Rust app.

use std::{
    io,
    path::{Path, PathBuf},
};

const SWIFT_DATA_DIRECTORY: &str = "g-calendar";
pub(crate) const RUST_DATA_DIRECTORY: &str = "g-calendar-rust";

pub(crate) fn swift_support_root(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join(SWIFT_DATA_DIRECTORY)
}

pub(crate) fn rust_support_root(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join(RUST_DATA_DIRECTORY)
}

#[cfg(target_vendor = "apple")]
pub(crate) fn prepare_rust_support_root() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| io::Error::other("user home is unavailable"))?;
    prepare_under_root(&home)
}

#[cfg(target_vendor = "apple")]
fn prepare_under_root(home: &Path) -> io::Result<PathBuf> {
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
    };

    let root = rust_support_root(home);
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("invalid application support directory"))?;
    fs::create_dir_all(parent)?;
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&root)?;
    if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Rust application support is not a private directory",
        ));
    }
    Ok(root)
}

/// Imports only documented user choices; source defaults remain read-only.
#[cfg(target_vendor = "apple")]
pub(crate) fn migrate_legacy_settings() {
    if let (Some(old), Some(new)) = (swift_user_defaults(), rust_user_defaults()) {
        import_settings(&old, &new);
    }
}

#[cfg(target_vendor = "apple")]
fn import_settings(old: &objc2_foundation::NSUserDefaults, new: &objc2_foundation::NSUserDefaults) {
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;

    let imported = NSString::from_str("officialSwiftSettingsImported.v1");
    if new.boolForKey(&imported) {
        return;
    }
    for key in [
        "appAppearance",
        "calendarWeekStart",
        "requestedGoogleTransport",
        "gwsExecutablePath",
    ] {
        let key = NSString::from_str(key);
        if new.objectForKey(&key).is_none()
            && let Some(value) = old.stringForKey(&key)
        {
            let object: &AnyObject = value.as_ref();
            // SAFETY: the string is a supported Foundation defaults value.
            unsafe { new.setObject_forKey(Some(object), &key) };
        }
    }
    for key in [
        "initialPreferencesCompleted.v1",
        "automaticAppUpdatesEnabled",
        "diagnosticLoggingEnabled",
    ] {
        let key = NSString::from_str(key);
        if new.objectForKey(&key).is_none() && old.objectForKey(&key).is_some() {
            new.setBool_forKey(old.boolForKey(&key), &key);
        }
    }
    let shortcuts =
        NSString::from_str(crate::shortcut_preferences::WorkspaceShortcutSettings::STORAGE_KEY);
    if new.objectForKey(&shortcuts).is_none()
        && let Some(value) = old.dataForKey(&shortcuts)
        && value.len() <= 1024 * 1024
    {
        let object: &AnyObject = value.as_ref();
        // SAFETY: NSData is a supported defaults value; its JSON is parsed separately.
        unsafe { new.setObject_forKey(Some(object), &shortcuts) };
    }
    new.setBool_forKey(true, &imported);
}

#[cfg(target_vendor = "apple")]
pub(crate) fn swift_user_defaults() -> Option<objc2::rc::Retained<objc2_foundation::NSUserDefaults>>
{
    user_defaults_for_domain("com.alexbeketov.gcalendar")
}

#[cfg(target_vendor = "apple")]
fn user_defaults_for_domain(
    domain: &str,
) -> Option<objc2::rc::Retained<objc2_foundation::NSUserDefaults>> {
    use objc2::AnyThread;
    use objc2_foundation::{NSString, NSUserDefaults};

    let domain = NSString::from_str(domain);
    NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&domain))
}

/// Explicit suite, not a process-dependent standard domain. A bare terminal
/// launch and Launch Services launch therefore use the same Rust preferences.
#[cfg(target_vendor = "apple")]
pub(crate) fn rust_user_defaults() -> Option<objc2::rc::Retained<objc2_foundation::NSUserDefaults>>
{
    user_defaults_for_domain("com.alexbeketov.gcalendar.rust.preferences")
}

/// Import active, account-scoped metadata before constructing the stores.
/// Never import the Swift cached snapshot, old pending mutations, logs or archived reminders.
#[cfg(target_vendor = "apple")]
pub(crate) fn migrate_legacy_profile_metadata(
    namespace: &str,
    transport: crate::google_transport::GoogleTransportKind,
) -> io::Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| io::Error::other("user home is unavailable"))?;
    import_profile_metadata(&home, namespace, transport)
}

#[cfg(target_vendor = "apple")]
fn import_profile_metadata(
    home: &Path,
    namespace: &str,
    transport: crate::google_transport::GoogleTransportKind,
) -> io::Result<()> {
    use crate::google_transport::GoogleTransportKind;
    use std::{fs, os::unix::fs::DirBuilderExt};

    if namespace.len() != 64
        || !namespace
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(io::Error::other("invalid local profile"));
    }

    fn directory(path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(_) => Err(io::Error::other("profile path is not a directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    let legacy_root = swift_support_root(home);
    if !directory(&legacy_root)? {
        return Ok(());
    }
    let (source, scope) = match transport {
        GoogleTransportKind::Rest => {
            let rest = legacy_root.join("rest");
            if !directory(&rest)? {
                return Ok(());
            }
            (rest.join(namespace), "rest")
        }
        GoogleTransportKind::Gws => (legacy_root, "gws"),
    };
    if !directory(&source)? {
        return Ok(());
    }
    let profiles = prepare_under_root(home)?.join(scope);
    let destination = profiles.join(namespace);
    for path in [&profiles, &destination] {
        if !directory(path)? {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && directory(path)? => {}
                Err(error) => return Err(error),
            }
        }
    }
    let marker = destination.join("official-swift-metadata-import-v1");
    match fs::symlink_metadata(&marker) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => return Err(io::Error::other("invalid metadata import marker")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    const TASKS: &str = "local-task-metadata.json";
    const EVENTS: &str = "local-event-reminders.json";
    import_metadata_file::<crate::local_task_metadata::LocalTaskMetadata>(
        &source.join(TASKS),
        &destination.join(TASKS),
    )?;
    import_metadata_file::<crate::local_event_reminders::LocalEventReminderRecord>(
        &source.join(EVENTS),
        &destination.join(EVENTS),
    )?;
    write_migration_file(&marker, b"1")
}

#[cfg(target_vendor = "apple")]
fn import_metadata_file<T: serde::de::DeserializeOwned + serde::Serialize>(
    source: &Path,
    destination: &Path,
) -> io::Result<()> {
    use std::{collections::BTreeMap, fs, io::Read};

    fn read<T: serde::de::DeserializeOwned>(
        path: &Path,
    ) -> io::Result<Option<BTreeMap<String, T>>> {
        const MAX_BYTES: u64 = 16 * 1024 * 1024;
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {}
            Ok(_) => return Err(io::Error::other("invalid metadata file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::other("metadata file too large"));
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other)
    }

    let Some(legacy) = read::<T>(source)? else {
        return Ok(());
    };
    let mut current = read::<T>(destination)?.unwrap_or_default();
    let before = current.len();
    for (key, value) in legacy {
        current.entry(key).or_insert(value);
    }
    if before != current.len() {
        let data = serde_json::to_vec(&current).map_err(io::Error::other)?;
        if data.len() > 16 * 1024 * 1024 {
            return Err(io::Error::other("merged metadata exceeds size limit"));
        }
        write_migration_file(destination, &data)?;
    }
    Ok(())
}

#[cfg(target_vendor = "apple")]
fn write_migration_file(destination: &Path, data: &[u8]) -> io::Result<()> {
    use std::{
        fs,
        io::Write,
        os::unix::fs::OpenOptionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let temporary = destination.with_extension(format!(
        "{}-{}.migration.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = file.write_all(data).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&temporary, destination));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(all(test, target_vendor = "apple"))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!(
            "rust-calendar-support-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ))
    }

    #[test]
    fn settings_import_is_whitelisted_and_preserves_a_rust_choice() {
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let suffix = format!("{}-{sequence}", std::process::id());
        let old_domain = format!("g-calendar-migration-fixture.swift.{suffix}");
        let new_domain = format!("g-calendar-migration-fixture.current.{suffix}");
        let old = user_defaults_for_domain(&old_domain).unwrap();
        let new = user_defaults_for_domain(&new_domain).unwrap();
        let updates = NSString::from_str("automaticAppUpdatesEnabled");
        let diagnostics = NSString::from_str("diagnosticLoggingEnabled");
        let shortcuts =
            NSString::from_str(crate::shortcut_preferences::WorkspaceShortcutSettings::STORAGE_KEY);
        let arbitrary = NSString::from_str("arbitrary-fixture-setting");
        let appearance = NSString::from_str("appAppearance");
        let dark = NSString::from_str("Тёмная");
        let value: &AnyObject = dark.as_ref();
        // SAFETY: this test exclusively uses defaults suites with a fixture name.
        unsafe { old.setObject_forKey(Some(value), &appearance) };
        let shortcut_data = objc2_foundation::NSData::with_bytes(b"fixture");
        let shortcut_object: &AnyObject = shortcut_data.as_ref();
        unsafe { old.setObject_forKey(Some(shortcut_object), &shortcuts) };
        old.setBool_forKey(true, &updates);
        old.setBool_forKey(true, &diagnostics);
        old.setBool_forKey(true, &arbitrary);
        new.setBool_forKey(false, &diagnostics);
        import_settings(&old, &new);
        assert!(new.boolForKey(&updates));
        assert!(!new.boolForKey(&diagnostics));
        assert!(old.boolForKey(&diagnostics));
        assert!(new.objectForKey(&arbitrary).is_none());
        assert_eq!(new.stringForKey(&appearance).unwrap().to_string(), "Тёмная");
        assert_eq!(new.dataForKey(&shortcuts).unwrap().to_vec(), b"fixture");
        new.removeObjectForKey(&updates);
        import_settings(&old, &new);
        assert!(new.objectForKey(&updates).is_none());
        old.removePersistentDomainForName(&NSString::from_str(&old_domain));
        new.removePersistentDomainForName(&NSString::from_str(&new_domain));
    }

    #[test]
    fn profile_import_keeps_newer_values_ignores_journal_and_never_resurrects_a_deletion() {
        use crate::google_transport::GoogleTransportKind::Rest;
        let home = scratch();
        let namespace = "a".repeat(64);
        let source = swift_support_root(&home).join("rest").join(&namespace);
        fs::create_dir_all(&source).unwrap();
        let initial = br#"{"old-only":{"favorite":true},"shared":{"favorite":false}}"#;
        fs::write(source.join("local-task-metadata.json"), initial).unwrap();
        let sample = "pending-verification.json";
        fs::write(source.join(sample), b"never imported").unwrap();
        let destination = prepare_under_root(&home)
            .unwrap()
            .join("rest")
            .join(&namespace);
        fs::create_dir_all(&destination).unwrap();
        let tasks = destination.join("local-task-metadata.json");
        fs::write(
            &tasks,
            br#"{"shared":{"favorite":true},"new-only":{"favorite":false}}"#,
        )
        .unwrap();

        import_profile_metadata(&home, &namespace, Rest).unwrap();
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(&tasks).unwrap()).unwrap();
        assert_eq!(migrated["old-only"]["favorite"], true);
        assert_eq!(migrated["shared"]["favorite"], true);
        assert_eq!(migrated["new-only"]["favorite"], false);
        assert_eq!(
            fs::read(source.join("local-task-metadata.json")).unwrap(),
            initial
        );
        assert!(!destination.join(sample).exists());
        assert_eq!(
            fs::metadata(&tasks).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::remove_file(&tasks).unwrap();
        import_profile_metadata(&home, &namespace, Rest).unwrap();
        assert!(!tasks.exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn profile_import_rejects_malformed_and_linked_sources_without_overwriting() {
        use crate::google_transport::GoogleTransportKind::Gws;
        let home = scratch();
        let namespace = "b".repeat(64);
        let source = swift_support_root(&home);
        fs::create_dir_all(&source).unwrap();
        let tasks = source.join("local-task-metadata.json");
        fs::write(&tasks, b"not-json").unwrap();
        assert!(import_profile_metadata(&home, "../source", Gws).is_err());
        assert!(import_profile_metadata(&home, &namespace, Gws).is_err());
        let destination = rust_support_root(&home).join("gws").join(&namespace);
        assert!(
            !destination
                .join("official-swift-metadata-import-v1")
                .exists()
        );
        assert_eq!(fs::read(&tasks).unwrap(), b"not-json");
        fs::remove_file(&tasks).unwrap();
        let target = home.join("fixture.json");
        fs::write(&target, br#"{"linked":{"favorite":true}}"#).unwrap();
        symlink(target, &tasks).unwrap();
        assert!(import_profile_metadata(&home, &namespace, Gws).is_err());
        assert!(!destination.join("local-task-metadata.json").exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn data_root_is_private_distinct_and_idempotent() {
        let home = scratch();
        let swift = swift_support_root(&home);
        fs::create_dir_all(&swift).unwrap();
        let sentinel = swift.join("legacy-data");
        fs::write(&sentinel, b"preserve").unwrap();
        let rust = prepare_under_root(&home).unwrap();
        assert_ne!(rust, swift);
        assert_eq!(rust, rust_support_root(&home));
        assert_eq!(
            fs::metadata(rust).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(prepare_under_root(&home).unwrap(), rust_support_root(&home));
        assert_eq!(fs::read(sentinel).unwrap(), b"preserve");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn bridge_refuses_a_symlink_to_swift_data() {
        let home = scratch();
        let swift = swift_support_root(&home);
        fs::create_dir_all(&swift).unwrap();
        symlink(swift, rust_support_root(&home)).unwrap();
        assert!(prepare_under_root(&home).is_err());
        fs::remove_dir_all(home).unwrap();
    }
}
