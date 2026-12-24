//! Times and lengths in words. Always cut off, never rounded up: a clock that says 0:05 has reached 0:05.

use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Detail {
    Seconds,
    Tenths,
    /// To the thousandth: tells frames apart up to 1000 a second.
    Exact,
}

/// 4:12, 4:12.3, 4:12.345 or 1:02:03
pub fn clock(seconds: f64, detail: Detail) -> String {
    // half a thousandth forward, or 0.3 would read 0.299
    let ms = ((if seconds.is_finite() { seconds.max(0.0) } else { 0.0 }) * 1000.0 + 0.5) as u64;
    let (s, ms) = (ms / 1000, ms % 1000);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    let whole = if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") };
    match detail {
        Detail::Seconds => whole,
        Detail::Tenths => format!("{whole}.{}", ms / 100),
        Detail::Exact => format!("{whole}.{ms:03}"),
    }
}

/// A day by the calendar on the wall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Day {
    pub year: i64,
    /// 1-12
    pub month: i64,
    pub day: i64,
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// The day and the minute in it, by the clock on the wall.
fn on_the_wall(at: SystemTime) -> (Day, i64) {
    let now = local(at);
    #[cfg(windows)]
    let [year, month, day, hour, minute] = [now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute].map(i64::from);
    #[cfg(not(windows))]
    let [year, month, day, hour, minute] = [now.tm_year + 1900, now.tm_mon + 1, now.tm_mday, now.tm_hour, now.tm_min].map(i64::from);
    (Day { year, month, day }, hour * 60 + minute)
}

/// How many minutes there are from what a clock on the wall said then (year, month, day, hour, minute) to this.
pub fn minutes_from([year, month, day, hour, minute]: [i64; 5], to: SystemTime) -> i64 {
    let (end, minutes) = on_the_wall(to);
    (end.number() - Day { year, month, day }.number()) * 24 * 60 + minutes - hour * 60 - minute
}

impl Day {
    pub fn of(at: SystemTime) -> Day {
        on_the_wall(at).0
    }

    /// Days since 1 January 1970. The year begins in March here, so that the odd day is its last.
    fn number(self) -> i64 {
        let (year, month) = if self.month > 2 { (self.year, self.month - 3) } else { (self.year - 1, self.month + 9) };
        let (age, year) = (year.div_euclid(400), year.rem_euclid(400));
        age * 146_097 + year * 365 + year / 4 - year / 100 + (153 * month + 2) / 5 + self.day - 1 - 719_468
    }

    /// "Today", "Yesterday", "Monday", then "15 December" and "15 December 2025".
    pub fn told(self, today: Day) -> String {
        let written = || self.written();
        match today.number() - self.number() {
            0 => "Today".into(),
            1 => "Yesterday".into(),
            // 1970 began on a Thursday
            2..=6 => DAYS[(self.number() + 3).rem_euclid(7) as usize].into(),
            _ if self.year == today.year => written(),
            _ => format!("{} {}", written(), self.year),
        }
    }
}

impl Day {
    fn written(self) -> String {
        format!("{} {}", self.day, MONTHS[(self.month - 1).clamp(0, 11) as usize])
    }

    /// "15 December", where the day is told by another name.
    pub fn date(self, today: Day) -> Option<String> {
        (0..=6).contains(&(today.number() - self.number())).then(|| self.written())
    }
}

/// By the clock on the wall.
#[cfg(windows)]
fn local(at: SystemTime) -> windows::Win32::Foundation::SYSTEMTIME {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // Windows counts tenths of a microsecond from the year 1601
    let since = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64 / 100) + 116_444_736_000_000_000;
    let file = FILETIME { dwLowDateTime: since as u32, dwHighDateTime: (since >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&file, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
    }
    local
}

/// 21:23, or 9:23 PM where Windows is set to that.
#[cfg(windows)]
pub fn time_of_day(at: SystemTime) -> String {
    use windows::core::PCWSTR;
    use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    let mut text = [0; 32];
    let written = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local(at)), PCWSTR::null(), Some(&mut text)) };
    // it counts the zero at the end as well
    String::from_utf16_lossy(&text[..(written.max(1) - 1) as usize])
}

/// By the clock on the wall.
#[cfg(not(windows))]
pub fn local(at: SystemTime) -> libc::tm {
    let seconds = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: numbers and a pointer nobody looks at, which may all be zero
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut local) };
    local
}

/// 21:23, or 9:23 PM where the Mac is set to that.
#[cfg(target_os = "macos")]
pub fn time_of_day(at: SystemTime) -> String {
    use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle};
    let since = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let (date, no, short) = (NSDate::dateWithTimeIntervalSince1970(since), NSDateFormatterStyle::NoStyle, NSDateFormatterStyle::ShortStyle);
    // the space before PM is a narrow one, which not every font has
    NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(&date, no, short).to_string().replace('\u{202f}', " ")
}

/// 21:23, or 9:23 PM where the language is one that counts to twelve.
#[cfg(target_os = "linux")]
pub fn time_of_day(at: SystemTime) -> String {
    use std::sync::OnceLock;
    static TO_TWELVE: OnceLock<bool> = OnceLock::new();
    let to_twelve = *TO_TWELVE.get_or_init(|| unsafe {
        // of its own, because mpv only works with the plain one for the whole process
        let language = libc::newlocale(libc::LC_TIME_MASK, c"".as_ptr(), std::ptr::null_mut());
        if language.is_null() {
            return false;
        }
        let form = std::ffi::CStr::from_ptr(libc::nl_langinfo_l(libc::T_FMT, language)).to_string_lossy().into_owned();
        libc::freelocale(language);
        ["%r", "%I", "%l", "%p"].iter().any(|part| form.contains(part))
    });
    let local = local(at);
    in_words(local.tm_hour, local.tm_min, to_twelve)
}

#[cfg(target_os = "linux")]
fn in_words(hour: i32, minute: i32, to_twelve: bool) -> String {
    if to_twelve {
        format!("{}:{minute:02} {}", (hour + 11) % 12 + 1, if hour < 12 { "AM" } else { "PM" })
    } else {
        format!("{hour:02}:{minute:02}")
    }
}

/// 6.0 s, or 1:05 from a minute on
pub fn length(seconds: f64) -> String {
    if seconds < 59.95 {
        format!("{seconds:.1} s")
    } else {
        clock(seconds, Detail::Seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_a_clock() {
        assert_eq!(clock(0.0, Detail::Seconds), "0:00");
        assert_eq!(clock(252.9, Detail::Seconds), "4:12");
        assert_eq!(clock(3723.0, Detail::Seconds), "1:02:03");
        assert_eq!(clock(-3.0, Detail::Seconds), "0:00");
        assert_eq!(clock(f64::NAN, Detail::Seconds), "0:00");
        assert_eq!(clock(14.36, Detail::Tenths), "0:14.3");
        assert_eq!(clock(14.405, Detail::Exact), "0:14.405");
        assert_eq!(clock(0.3, Detail::Tenths), "0:00.3");
    }

    #[test]
    fn the_time_of_day_goes_by_the_clock_on_the_wall() {
        let at = |seconds: u64| time_of_day(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_766_000_000 + seconds));
        let (one, next) = (at(0), at(60));
        assert!(one.contains(|c: char| c.is_ascii_digit()) && one.chars().count() >= 4, "{one}");
        assert_ne!(one, next);
        assert_eq!(at(86_400), one, "a day later");
    }

    #[test]
    fn days_are_told_by_their_names_for_a_week() {
        let day = |year, month, day| Day { year, month, day };
        let today = day(2026, 12, 23);
        let told = |y, m, d| day(y, m, d).told(today);
        assert_eq!([told(2026, 12, 23), told(2026, 12, 22), told(2026, 12, 21), told(2026, 12, 17)], ["Today", "Yesterday", "Monday", "Thursday"]);
        // the same day of the week would be today's name
        assert_eq!([told(2026, 12, 16), told(2025, 12, 23)], ["16 December", "23 December 2025"]);
        // a clock that was set back
        assert_eq!(told(2026, 12, 24), "24 December");
        assert_eq!(day(1970, 1, 1).number(), 0);
        assert_eq!([day(2024, 3, 1).number() - day(2024, 2, 28).number(), day(2026, 3, 1).number() - day(2026, 2, 28).number()], [2, 1]);
        assert_eq!(day(2026, 1, 1).told(day(2026, 1, 3)), "Thursday");
        let now = Day::of(SystemTime::now());
        assert_eq!(now.told(now), "Today");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn noon_and_midnight_are_twelve() {
        assert_eq!([(0, 5), (9, 23), (12, 0), (21, 23)].map(|(h, m)| in_words(h, m, true)), ["12:05 AM", "9:23 AM", "12:00 PM", "9:23 PM"]);
        assert_eq!([(0, 5), (21, 23)].map(|(h, m)| in_words(h, m, false)), ["00:05", "21:23"]);
    }

    #[test]
    fn short_lengths_have_tenths() {
        assert_eq!(length(9.245), "9.2 s");
        assert_eq!(length(59.94), "59.9 s");
        assert_eq!(length(59.96), "0:59");
        assert_eq!(length(65.0), "1:05");
    }
}
