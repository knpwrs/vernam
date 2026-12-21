//! Desktop's "Time format" setting (Settings > Appearance): System,
//! 12-hour or 24-hour, and the times of day it formats. Shared by the GUI
//! and the terminal app, which read the same account setting.
//!
//! Desktop keeps the choice per device (`ephemeralConfig`'s
//! `hourCycleOverride`); here it's an account setting like the theme, so
//! with several accounts only the shown one's applies.

use std::cell::Cell;
use std::sync::OnceLock;

use chrono::{DateTime, TimeZone};

/// Settings key: the time format, `"Prefer12"` or `"Prefer24"` (Desktop's
/// `HourCyclePreference` values), anything else following the system.
pub const SETTING_TIME_FORMAT: &str = "time_format";

/// The time format chosen in Settings (Desktop's `HourCycleOverride`,
/// `ts/types/I18N.std.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeFormat {
    /// What macOS forces, else the region's clock, else 12-hour.
    #[default]
    System,
    Hour12,
    Hour24,
}

impl TimeFormat {
    /// In the order Desktop lists them.
    pub const ALL: [TimeFormat; 3] = [Self::System, Self::Hour12, Self::Hour24];

    /// Reads a stored value as Desktop's `parseHourCycleOverride` does:
    /// anything but the two choices follows the system.
    pub fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("Prefer12") => Self::Hour12,
            Some("Prefer24") => Self::Hour24,
            _ => Self::System,
        }
    }

    pub fn as_setting(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Hour12 => "Prefer12",
            Self::Hour24 => "Prefer24",
        }
    }

    /// Desktop's labels (`Preferences__TimeFormat__System`, `__12Hour`,
    /// `__24Hour`).
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Hour12 => "12-hour",
            Self::Hour24 => "24-hour",
        }
    }

    /// The clock it shows (Desktop's `getHourCyclePreference`,
    /// `app/main.main.ts`).
    pub fn hour_cycle(self) -> HourCycle {
        match self {
            Self::System => system_hour_cycle(),
            Self::Hour12 => HourCycle::H12,
            Self::Hour24 => HourCycle::H24,
        }
    }
}

/// A 12-hour clock ("3:41 PM") or a 24-hour one ("15:41").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HourCycle {
    H12,
    H24,
}

impl HourCycle {
    /// The `chrono` format of a time of day: hours and minutes.
    pub fn pattern(self) -> &'static str {
        match self {
            Self::H12 => "%-I:%M %p",
            // en-US with `hourCycle: 'h23'` pads the hour ("09:05").
            Self::H24 => "%H:%M",
        }
    }

    /// [`pattern`](Self::pattern) with seconds.
    pub fn pattern_with_seconds(self) -> &'static str {
        match self {
            Self::H12 => "%-I:%M:%S %p",
            Self::H24 => "%H:%M:%S",
        }
    }

    /// "3:41 PM" or "15:41".
    pub fn format<Tz: TimeZone>(self, time: &DateTime<Tz>) -> String
    where
        Tz::Offset: std::fmt::Display,
    {
        time.format(self.pattern()).to_string()
    }
}

/// System's clock: what macOS forces in System Settings > General >
/// Date & Time ("24-hour time"), else the region's own (Desktop's
/// `getOsHourCyclePreference`, then `Intl.DateTimeFormat` with the
/// system's locales, `ts/util/formatTimestamp.dom.ts`), else 12-hour.
/// Read once: Desktop reads it as its window opens.
pub fn system_hour_cycle() -> HourCycle {
    static SYSTEM: OnceLock<HourCycle> = OnceLock::new();
    *SYSTEM.get_or_init(|| read_forced().or_else(read_region).unwrap_or(HourCycle::H12))
}

#[cfg(target_os = "macos")]
fn read_forced() -> Option<HourCycle> {
    use objc2_foundation::{NSUserDefaults, ns_string};
    let defaults = NSUserDefaults::standardUserDefaults();
    os_choice(
        defaults.boolForKey(ns_string!("AppleICUForce24HourTime")),
        defaults.boolForKey(ns_string!("AppleICUForce12HourTime")),
    )
}

/// The current locale's clock, from the hour pattern it uses ("j" is
/// the locale's preferred hour; an "a" marks AM and PM).
#[cfg(target_os = "macos")]
fn read_region() -> Option<HourCycle> {
    use objc2_foundation::{NSDateFormatter, NSLocale, ns_string};
    let locale = NSLocale::currentLocale();
    let pattern = NSDateFormatter::dateFormatFromTemplate_options_locale(ns_string!("j"), 0, Some(&locale))?;
    Some(pattern_cycle(&pattern.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn read_forced() -> Option<HourCycle> {
    None
}

#[cfg(not(target_os = "macos"))]
fn read_region() -> Option<HourCycle> {
    None
}

/// A locale's hour pattern ("h a", "HH", "a h"): 12-hour when it has an
/// AM/PM marker outside quoted text.
fn pattern_cycle(pattern: &str) -> HourCycle {
    let unquoted: String = pattern.split('\'').step_by(2).collect();
    if unquoted.contains('a') || unquoted.contains('b') || unquoted.contains('B') { HourCycle::H12 } else { HourCycle::H24 }
}

/// Forced 24-hour time wins over forced 12-hour, as in Desktop.
fn os_choice(force_24: bool, force_12: bool) -> Option<HourCycle> {
    if force_24 {
        Some(HourCycle::H24)
    } else if force_12 {
        Some(HourCycle::H12)
    } else {
        None
    }
}

thread_local! {
    /// The time format of the account on screen, for the thread that
    /// draws it. Per thread so each test keeps its own.
    static SHOWN: Cell<TimeFormat> = const { Cell::new(TimeFormat::System) };
}

/// The account on screen's time format: every time drawn after follows it.
/// Call it on the thread that draws.
pub fn set_shown(format: TimeFormat) {
    SHOWN.with(|shown| shown.set(format));
}

/// The account on screen's time format, as chosen.
pub fn shown_format() -> TimeFormat {
    SHOWN.with(Cell::get)
}

/// The clock the account on screen shows.
pub fn shown() -> HourCycle {
    SHOWN.with(Cell::get).hour_cycle()
}

/// A time of day in the account on screen's format: "3:41 PM" or "15:41".
pub fn time_of_day<Tz: TimeZone>(time: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    shown().format(time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn stored_values_parse_as_desktop_does() {
        assert_eq!(TimeFormat::from_setting(None), TimeFormat::System);
        assert_eq!(TimeFormat::from_setting(Some("Prefer12")), TimeFormat::Hour12);
        assert_eq!(TimeFormat::from_setting(Some("Prefer24")), TimeFormat::Hour24);
        assert_eq!(TimeFormat::from_setting(Some("UnknownPreference")), TimeFormat::System);
        assert_eq!(TimeFormat::from_setting(Some("24")), TimeFormat::System);
        for format in TimeFormat::ALL {
            assert_eq!(TimeFormat::from_setting(Some(format.as_setting())), format);
        }
        assert_eq!(TimeFormat::ALL.map(TimeFormat::label), ["System", "12-hour", "24-hour"]);
    }

    #[test]
    fn system_follows_what_macos_forces_else_the_region() {
        assert_eq!(os_choice(true, false), Some(HourCycle::H24));
        assert_eq!(os_choice(true, true), Some(HourCycle::H24), "24-hour wins");
        assert_eq!(os_choice(false, true), Some(HourCycle::H12));
        assert_eq!(os_choice(false, false), None);
        assert_eq!(pattern_cycle("h a"), HourCycle::H12);
        assert_eq!(pattern_cycle("a h"), HourCycle::H12);
        assert_eq!(pattern_cycle("HH"), HourCycle::H24);
        assert_eq!(pattern_cycle("HH 'Uhr'"), HourCycle::H24, "quoted text isn't a marker");
        assert_eq!(TimeFormat::Hour12.hour_cycle(), HourCycle::H12);
        assert_eq!(TimeFormat::Hour24.hour_cycle(), HourCycle::H24);
    }

    #[test]
    fn times_format_both_ways() {
        let afternoon = Utc.with_ymd_and_hms(2026, 3, 3, 15, 41, 7).unwrap();
        let morning = Utc.with_ymd_and_hms(2026, 3, 3, 9, 5, 0).unwrap();
        let midnight = Utc.with_ymd_and_hms(2026, 3, 3, 0, 30, 0).unwrap();
        assert_eq!(HourCycle::H12.format(&afternoon), "3:41 PM");
        assert_eq!(HourCycle::H24.format(&afternoon), "15:41");
        assert_eq!(HourCycle::H12.format(&morning), "9:05 AM");
        assert_eq!(HourCycle::H24.format(&morning), "09:05");
        assert_eq!(HourCycle::H12.format(&midnight), "12:30 AM");
        assert_eq!(HourCycle::H24.format(&midnight), "00:30");
        assert_eq!(afternoon.format(HourCycle::H12.pattern_with_seconds()).to_string(), "3:41:07 PM");
        assert_eq!(afternoon.format(HourCycle::H24.pattern_with_seconds()).to_string(), "15:41:07");

        set_shown(TimeFormat::Hour24);
        assert_eq!(time_of_day(&afternoon), "15:41");
        set_shown(TimeFormat::Hour12);
        assert_eq!(time_of_day(&afternoon), "3:41 PM");
        set_shown(TimeFormat::System);
        assert_eq!(shown(), system_hour_cycle());
    }
}
