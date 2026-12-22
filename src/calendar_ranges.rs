use crate::calendar_policy::CalendarTimeGridLayout;
use crate::domain::DateOnly;
use chrono::{DateTime, Datelike, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Utc, Weekday};
use chrono_tz::{GapInfo, Tz};

/// A displayed calendar period, following Gregorian calendar arithmetic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalendarPresentationMode {
    Day,
    Week,
    Month,
}

/// Half-open UTC range for a period displayed in one IANA timezone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalendarDateRange {
    pub start: DateTime<Utc>,
    pub end_exclusive: DateTime<Utc>,
    pub time_zone: Tz,
}

/// Date range and navigation policy for calendar views.
pub struct CalendarDatePolicy;

impl CalendarDatePolicy {
    /// Gets the day, week, or month grid containing an instant.
    ///
    /// `first_weekday` follows Foundation's numbering: Sunday is 1 and
    /// Saturday is 7. It affects week and month views only.
    pub fn range_containing(
        instant: DateTime<Utc>,
        mode: CalendarPresentationMode,
        time_zone: Tz,
        first_weekday: u32,
    ) -> Option<CalendarDateRange> {
        if !(1..=7).contains(&first_weekday) {
            return None;
        }

        let local_date = instant.with_timezone(&time_zone).date_naive();
        let local_date =
            DateOnly::from_ymd(local_date.year(), local_date.month(), local_date.day())?;
        let (start_date, end_date) = match mode {
            CalendarPresentationMode::Day => (local_date, local_date.checked_add_days(1)?),
            CalendarPresentationMode::Week => {
                let offset = weekday_offset(local_date.as_naive_date().weekday(), first_weekday)?;
                let start = local_date.checked_add_days(-i64::from(offset))?;
                (start, start.checked_add_days(7)?)
            }
            CalendarPresentationMode::Month => month_grid_dates(local_date, first_weekday)?,
        };

        let start = first_day_start_on_or_after(start_date, time_zone)?;
        let end_exclusive = first_day_start_on_or_after(end_date, time_zone)?;
        (start < end_exclusive).then_some(CalendarDateRange {
            start,
            end_exclusive,
            time_zone,
        })
    }

    /// Moves by calendar days, weeks, or months. Month navigation is anchored
    /// to the first of each month so January 31 -> February cannot skip March.
    pub fn moving(
        instant: DateTime<Utc>,
        amount: i32,
        mode: CalendarPresentationMode,
        time_zone: Tz,
    ) -> Option<DateTime<Utc>> {
        let local = instant.with_timezone(&time_zone).naive_local();
        if mode == CalendarPresentationMode::Month {
            let month_index = i64::from(local.year()) * 12 + i64::from(local.month0());
            let target_index = month_index.checked_add(i64::from(amount))?;
            let year = i32::try_from(target_index.div_euclid(12)).ok()?;
            let month = u32::try_from(target_index.rem_euclid(12) + 1).ok()?;
            let target = NaiveDate::from_ymd_opt(year, month, 1)?;
            return first_day_start_on_or_after(
                DateOnly::from_ymd(target.year(), target.month(), target.day())?,
                time_zone,
            );
        }

        let day_delta = match mode {
            CalendarPresentationMode::Day => i64::from(amount),
            CalendarPresentationMode::Week => i64::from(amount).checked_mul(7)?,
            CalendarPresentationMode::Month => unreachable!(),
        };
        let target_date = local
            .date()
            .checked_add_signed(chrono::TimeDelta::try_days(day_delta)?)?;
        let target_local = NaiveDateTime::new(target_date, local.time());
        resolve_local_datetime(target_local, time_zone)
    }

    /// Returns each actual local day start in the range. Advancing by the
    /// previous interval's exclusive end handles DST and skipped civil dates.
    pub fn days(range: &CalendarDateRange) -> Option<Vec<DateTime<Utc>>> {
        if range.start >= range.end_exclusive {
            return None;
        }

        let mut days = Vec::new();
        let mut current = range.start;
        while current < range.end_exclusive {
            let local_date = current.with_timezone(&range.time_zone).date_naive();
            let date = DateOnly::from_ymd(local_date.year(), local_date.month(), local_date.day())?;
            let interval = CalendarTimeGridLayout::day_interval(date, range.time_zone)?;
            if interval.start != current || interval.end_exclusive <= current {
                return None;
            }
            days.push(current);
            current = interval.end_exclusive;
        }
        (current == range.end_exclusive).then_some(days)
    }
}

fn month_grid_dates(date: DateOnly, first_weekday: u32) -> Option<(DateOnly, DateOnly)> {
    let month_start = NaiveDate::from_ymd_opt(date.year(), date.month(), 1)?;
    let next_month = if date.month() == 12 {
        NaiveDate::from_ymd_opt(date.year().checked_add(1)?, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)?
    };
    let leading = weekday_offset(month_start.weekday(), first_weekday)?;
    let trailing = weekday_trailing_offset(next_month.weekday(), first_weekday)?;
    let visible_start = month_start.checked_sub_days(chrono::Days::new(u64::from(leading)))?;
    let visible_end = next_month.checked_add_days(chrono::Days::new(u64::from(trailing)))?;
    Some((
        DateOnly::from_ymd(
            visible_start.year(),
            visible_start.month(),
            visible_start.day(),
        )?,
        DateOnly::from_ymd(visible_end.year(), visible_end.month(), visible_end.day())?,
    ))
}

fn weekday_offset(weekday: Weekday, first_weekday: u32) -> Option<u32> {
    if !(1..=7).contains(&first_weekday) {
        return None;
    }
    let first_weekday_from_sunday = first_weekday - 1;
    Some((weekday.num_days_from_sunday() + 7 - first_weekday_from_sunday) % 7)
}

fn weekday_trailing_offset(weekday: Weekday, first_weekday: u32) -> Option<u32> {
    (1..=7)
        .contains(&first_weekday)
        .then_some((first_weekday + 7 - weekday.number_from_sunday()) % 7)
}

fn first_day_start_on_or_after(date: DateOnly, time_zone: Tz) -> Option<DateTime<Utc>> {
    let mut current = date;
    loop {
        if let Some(interval) = CalendarTimeGridLayout::day_interval(current, time_zone) {
            return Some(interval.start);
        }
        current = current.checked_add_days(1)?;
    }
}

fn resolve_local_datetime(local: NaiveDateTime, time_zone: Tz) -> Option<DateTime<Utc>> {
    let resolved = match time_zone.from_local_datetime(&local) {
        LocalResult::Single(value) => value,
        LocalResult::Ambiguous(first, second) => {
            if first.timestamp_micros() <= second.timestamp_micros() {
                first
            } else {
                second
            }
        }
        LocalResult::None => GapInfo::new(&local, &time_zone)?.end?,
    };
    Some(resolved.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::{CalendarDatePolicy, CalendarPresentationMode};
    use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
    use chrono_tz::Tz;

    fn instant(date: &str, time_zone: Tz) -> DateTime<Utc> {
        let local = NaiveDateTime::parse_from_str(&format!("{date}T12:00:00"), "%Y-%m-%dT%H:%M:%S")
            .unwrap();
        time_zone
            .from_local_datetime(&local)
            .single()
            .unwrap()
            .with_timezone(&Utc)
    }

    fn day(range_start: DateTime<Utc>, time_zone: Tz) -> String {
        range_start
            .with_timezone(&time_zone)
            .date_naive()
            .to_string()
    }

    fn month_view(input: &str, time_zone: Tz, first_weekday: u32) -> (String, String, usize) {
        let range = CalendarDatePolicy::range_containing(
            instant(input, time_zone),
            CalendarPresentationMode::Month,
            time_zone,
            first_weekday,
        )
        .unwrap();
        let days = CalendarDatePolicy::days(&range).unwrap();
        (
            day(range.start, time_zone),
            day(range.end_exclusive, time_zone),
            days.len(),
        )
    }

    #[test]
    fn month_ranges_cover_complete_week_rows_and_leap_months() {
        let moscow: Tz = "Europe/Moscow".parse().unwrap();
        let la: Tz = "America/Los_Angeles".parse().unwrap();
        assert_eq!(
            month_view("2024-02-15", moscow, 2),
            ("2024-01-29".into(), "2024-03-04".into(), 35)
        );
        assert_eq!(
            month_view("2021-02-15", la, 2),
            ("2021-02-01".into(), "2021-03-01".into(), 28)
        );
        assert_eq!(
            month_view("2026-03-15", la, 2),
            ("2026-02-23".into(), "2026-04-06".into(), 42)
        );
        assert_eq!(
            month_view("2026-12-15", moscow, 2),
            ("2026-11-30".into(), "2027-01-04".into(), 35)
        );
    }

    #[test]
    fn weekday_choice_only_changes_week_and_month_views() {
        let zone: Tz = "America/Los_Angeles".parse().unwrap();
        let when = instant("2026-03-11", zone);
        for (first_weekday, expected) in [(2, "2026-03-09"), (1, "2026-03-08")] {
            let week = CalendarDatePolicy::range_containing(
                when,
                CalendarPresentationMode::Week,
                zone,
                first_weekday,
            )
            .unwrap();
            assert_eq!(day(week.start, zone), expected);
            assert_eq!(CalendarDatePolicy::days(&week).unwrap().len(), 7);
            let month = CalendarDatePolicy::range_containing(
                when,
                CalendarPresentationMode::Month,
                zone,
                first_weekday,
            )
            .unwrap();
            assert_eq!(
                day(month.start, zone),
                if first_weekday == 2 {
                    "2026-02-23"
                } else {
                    "2026-03-01"
                }
            );

            let single_day = CalendarDatePolicy::range_containing(
                when,
                CalendarPresentationMode::Day,
                zone,
                first_weekday,
            )
            .unwrap();
            assert_eq!(day(single_day.start, zone), "2026-03-11");
            assert_eq!(CalendarDatePolicy::days(&single_day).unwrap().len(), 1);
        }
        assert!(
            CalendarDatePolicy::range_containing(when, CalendarPresentationMode::Day, zone, 0,)
                .is_none()
        );
    }

    #[test]
    fn navigation_uses_local_calendar_days_and_month_starts() {
        let zone: Tz = "Europe/Moscow".parse().unwrap();
        let january = instant("2026-01-31", zone);
        let february =
            CalendarDatePolicy::moving(january, 1, CalendarPresentationMode::Month, zone).unwrap();
        let march =
            CalendarDatePolicy::moving(february, 1, CalendarPresentationMode::Month, zone).unwrap();
        assert_eq!(day(february, zone), "2026-02-01");
        assert_eq!(day(march, zone), "2026-03-01");

        let week =
            CalendarDatePolicy::moving(january, 1, CalendarPresentationMode::Week, zone).unwrap();
        assert_eq!(
            week.with_timezone(&zone)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            "2026-02-07 12:00"
        );
        let previous =
            CalendarDatePolicy::moving(january, -1, CalendarPresentationMode::Day, zone).unwrap();
        assert_eq!(day(previous, zone), "2026-01-30");
    }

    #[test]
    fn local_day_enumeration_uses_dst_length_and_real_boundaries() {
        let zone: Tz = "America/Los_Angeles".parse().unwrap();
        let week_instant = instant("2026-03-11", zone);
        let range = CalendarDatePolicy::range_containing(
            week_instant,
            CalendarPresentationMode::Week,
            zone,
            1,
        )
        .unwrap();
        let days = CalendarDatePolicy::days(&range).unwrap();
        assert_eq!(days.len(), 7);
        assert_eq!(
            days[0].with_timezone(&zone).date_naive().to_string(),
            "2026-03-08"
        );
        assert_eq!((range.end_exclusive - range.start).num_hours(), 167);

        let spring_day = instant("2026-03-08", zone);
        let day_range = CalendarDatePolicy::range_containing(
            spring_day,
            CalendarPresentationMode::Day,
            zone,
            2,
        )
        .unwrap();
        assert_eq!((day_range.end_exclusive - day_range.start).num_hours(), 23);
    }
}
