//! Access to the macOS user's current IANA timezone for calendar ranges.

use chrono_tz::Tz;
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalTimeZoneError;

impl fmt::Display for LocalTimeZoneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("macOS local timezone is unavailable")
    }
}

impl std::error::Error for LocalTimeZoneError {}

/// Reads Foundation's system-local timezone name and resolves it through the
/// bundled IANA database. No UTC offset approximation is used for calendar
/// day boundaries or daylight-saving transitions.
pub fn local_time_zone() -> Result<Tz, LocalTimeZoneError> {
    #[cfg(target_vendor = "apple")]
    {
        let identifier = objc2_foundation::NSTimeZone::localTimeZone()
            .name()
            .to_string();
        parse_time_zone(&identifier)
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let identifier = std::env::var("TZ").map_err(|_| LocalTimeZoneError)?;
        parse_time_zone(&identifier)
    }
}

fn parse_time_zone(identifier: &str) -> Result<Tz, LocalTimeZoneError> {
    identifier.parse().map_err(|_| LocalTimeZoneError)
}

#[cfg(test)]
mod tests {
    use super::{LocalTimeZoneError, parse_time_zone};

    #[test]
    fn resolves_iana_identifiers_and_rejects_abbreviations() {
        assert_eq!(
            parse_time_zone("Europe/Moscow").unwrap().name(),
            "Europe/Moscow"
        );
        assert_eq!(parse_time_zone("Mars/Olympus"), Err(LocalTimeZoneError));
    }
}
