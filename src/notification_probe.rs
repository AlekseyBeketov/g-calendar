//! Opt-in native notification check. Does not construct CalendarApp or open
//! Google, profile preferences, the Keychain, or the user's calendar snapshot.

use g_calendar::macos_notifications::{
    EVENT_NOTIFICATION_PREFIX, MacOSNotificationCenter, NotificationCenter, NotificationRequest,
    TASK_NOTIFICATION_PREFIX,
};
use objc2_foundation::NSArray;
use objc2_user_notifications::{UNNotification, UNUserNotificationCenter};
use std::ffi::{OsString, c_void};
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const FLAG: &str = "--check-notifications";
const CALLBACK_LIMIT: Duration = Duration::from_secs(5);
const HELP: &str = "Use --check-notifications, or --check-notifications={deliver|schedule-quit|verify-quit}:<token> (16–64 ASCII letters, digits or hyphens).";

#[derive(Debug, PartialEq, Eq)]
pub enum Stage {
    Status,
    Deliver(String),
    ScheduleQuit(String),
    VerifyQuit(String),
}

/// The probe takes precedence over all normal launch flags. Reject ambiguous
/// or malformed input rather than falling through to startup with a real account.
pub fn parse_args(args: &[OsString]) -> Result<Option<Stage>, &'static str> {
    let mut result = None;
    for arg in args {
        let Some(arg) = arg.to_str() else { continue };
        let stage = if arg == FLAG {
            Stage::Status
        } else if let Some(value) = arg.strip_prefix("--check-notifications=") {
            let (mode, token) = value.split_once(':').ok_or(HELP)?;
            if !(16..=64).contains(&token.len())
                || !token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                return Err(HELP);
            }
            match mode {
                "deliver" => Stage::Deliver(token.to_owned()),
                "schedule-quit" => Stage::ScheduleQuit(token.to_owned()),
                "verify-quit" => Stage::VerifyQuit(token.to_owned()),
                _ => return Err(HELP),
            }
        } else {
            continue;
        };
        if result.replace(stage).is_some() {
            return Err(HELP);
        }
    }
    Ok(result)
}

fn ids(token: &str) -> [String; 2] {
    [EVENT_NOTIFICATION_PREFIX, TASK_NOTIFICATION_PREFIX]
        .map(|prefix| format!("{prefix}native-smoke-v1.{token}"))
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: u8) -> i32;
}

fn run_loop_slice() {
    // SAFETY: the exported constant is a permanent native CFString and this
    // is called from main on the application's own run loop.
    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0) };
}

fn await_callback<T>(receiver: Receiver<T>) -> Result<T, &'static str> {
    let deadline = Instant::now() + CALLBACK_LIMIT;
    while Instant::now() < deadline {
        if let Ok(value) = receiver.try_recv() {
            return Ok(value);
        }
        run_loop_slice();
        std::thread::sleep(Duration::from_millis(5));
    }
    Err("macOS notification callback timed out")
}

fn pending(center: &MacOSNotificationCenter, ids: &[String; 2]) -> Result<[bool; 2], &'static str> {
    let (sender, receiver) = mpsc::channel();
    center.pending_identifiers(Box::new(move |result| {
        let _ = sender.send(result);
    }));
    let names = await_callback(receiver)?.map_err(|_| "could not read pending notifications")?;
    Ok(ids.each_ref().map(|id| names.contains(id)))
}

fn delivered(
    center: &UNUserNotificationCenter,
    ids: &[String; 2],
    delivered_before: Option<f64>,
) -> Result<[bool; 2], &'static str> {
    let expected = ids.clone();
    let (sender, receiver) = mpsc::channel();
    let callback = block2::RcBlock::new(move |notifications: NonNull<NSArray<UNNotification>>| {
        let mut matches = [false; 2];
        // SAFETY: Apple's completion block owns a live NSArray for this call.
        for entry in unsafe { notifications.as_ref() }.to_vec() {
            // Do not access titles, bodies, dates or metadata from real notifications.
            let id = entry.request().identifier().to_string();
            for i in 0..matches.len() {
                if expected[i] == id {
                    matches[i] |= delivered_before
                        .is_none_or(|cutoff| entry.date().timeIntervalSince1970() < cutoff);
                }
            }
        }
        let _ = sender.send(matches);
    });
    center.getDeliveredNotificationsWithCompletionHandler(&callback);
    await_callback(receiver)
}

fn cleanup(center: &MacOSNotificationCenter, ids: &[String; 2]) -> Result<(), &'static str> {
    for id in ids {
        let (sender, receiver) = mpsc::channel();
        center.cancel(
            id.clone(),
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        );
        await_callback(receiver)?.map_err(|_| "could not clean up synthetic notification")?;
    }
    Ok(())
}

fn schedule(
    center: &MacOSNotificationCenter,
    notifications: impl IntoIterator<Item = (usize, String)>,
    delay: i64,
) -> Result<(), &'static str> {
    let now = chrono::Utc::now();
    for (i, id) in notifications {
        let request = NotificationRequest {
            identifier: id,
            title: "Проверка уведомлений календаря".to_owned(),
            subtitle: None,
            body: match i {
                0 => "Синтетическое событие. Можно закрыть.",
                _ => "Синтетическая задача. Можно закрыть.",
            }
            .to_owned(),
            fire_date: now + chrono::TimeDelta::seconds(delay),
            metadata: Default::default(),
        };
        let (sender, receiver) = mpsc::channel();
        center.schedule(
            request,
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        );
        await_callback(receiver)?.map_err(|_| "macOS did not accept synthetic notification")?;
    }
    Ok(())
}

pub fn run(stage: Stage) -> Result<(), &'static str> {
    let started = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    let center = MacOSNotificationCenter::current();
    let native = UNUserNotificationCenter::currentNotificationCenter();
    let (sender, receiver) = mpsc::channel();
    center.status(Box::new(move |result| {
        let _ = sender.send(result);
    }));
    let status =
        await_callback(receiver)?.map_err(|_| "could not read macOS notification settings")?;
    println!(
        "NOTIFICATION_STATUS authorization={:?} alerts={:?} sound={:?} style={:?} foreground_delegate_ready={} pending={} delivered={}",
        status.authorization,
        status.alert_setting,
        status.sound_setting,
        status.alert_style,
        status.foreground_delegate_ready,
        status.pending_count,
        status.delivered_count
    );
    if stage == Stage::Status {
        return Ok(());
    }
    if !status.authorization.allows_scheduling() {
        return Err("macOS notification permission is not granted; the probe does not request it");
    }
    let (token, scoped_action) = match &stage {
        Stage::Deliver(token) => (token, "delivery-while-running"),
        Stage::ScheduleQuit(token) => (token, "schedule-then-quit"),
        Stage::VerifyQuit(token) => (token, "delivery-after-process-exit"),
        Stage::Status => unreachable!(),
    };
    let ids = ids(token);
    if pending(&center, &ids)?.contains(&true)
        || (matches!(stage, Stage::Deliver(_) | Stage::ScheduleQuit(_))
            && delivered(&native, &ids, None)?.contains(&true))
    {
        return Err("synthetic token is already present; use a fresh token");
    }
    if matches!(stage, Stage::Deliver(_)) {
        let result = (|| {
            for (i, id) in ids.iter().enumerate() {
                schedule(&center, [(i, id.clone())], 4)?;
                let deadline = Instant::now() + Duration::from_secs(12);
                loop {
                    if delivered(&native, &ids, None)?[i] {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(if i == 0 {
                            "test event not delivered"
                        } else {
                            "test task not delivered"
                        });
                    }
                    run_loop_slice();
                    std::thread::sleep(Duration::from_millis(120));
                }
                println!(
                    "NOTIFICATION_CONFIRMED kind={}",
                    if i == 0 { "event" } else { "task" }
                );
            }
            Ok(())
        })();
        cleanup(&center, &ids)?;
        result?;
        println!(
            "NOTIFICATION_DELIVERED action={scoped_action} event=true task=true scope=macos-delivered-not-banner"
        );
        return Ok(());
    }
    if matches!(stage, Stage::ScheduleQuit(_)) {
        let result = schedule(&center, ids.iter().cloned().enumerate(), 14)
            .and_then(|_| pending(&center, &ids));
        if result != Ok([true; 2]) {
            cleanup(&center, &ids)?;
            return Err("both exact synthetic requests were not confirmed pending");
        }
        println!("NOTIFICATION_PENDING action={scoped_action} event=true task=true");
        return Ok(());
    }
    let result = if delivered(&native, &ids, Some(started))? == [true; 2] {
        Ok(())
    } else {
        Err("both exact synthetic requests were not delivered before the verifier started")
    };
    cleanup(&center, &ids)?;
    result?;
    println!(
        "NOTIFICATION_DELIVERED action={scoped_action} event=true task=true scope=macos-delivered-not-banner"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn explicit_notification_probe_preempts_normal_or_capture_flags() {
        assert_eq!(
            parse_args(&args(&["--demo", "--check-startup", FLAG])),
            Ok(Some(Stage::Status))
        );
        assert_eq!(parse_args(&args(&["--demo"])), Ok(None));
    }

    #[test]
    fn notification_probe_rejects_bad_tokens_and_duplicates_before_launch() {
        for flags in [
            vec![FLAG, FLAG],
            vec!["--check-notifications=deliver"],
            vec!["--check-notifications=schedule-quit:bad/path#token-123"],
        ] {
            assert!(parse_args(&args(&flags)).is_err());
        }
        let t = "test-token-0000000";
        assert_eq!(
            parse_args(&args(&[&format!("--check-notifications=verify-quit:{t}")])),
            Ok(Some(Stage::VerifyQuit(t.to_owned())))
        );
        let [event, task] = ids(t);
        assert_eq!(event, "g-calendar.event.native-smoke-v1.test-token-0000000");
        assert_eq!(task, "g-calendar.task.native-smoke-v1.test-token-0000000");
    }
}
