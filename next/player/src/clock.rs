//! Times and lengths in words. Always cut off, never rounded up: a clock that says 0:05 has reached 0:05.

use std::time::SystemTime;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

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

/// 21:23, or 9:23 PM where Windows is set to that.
pub fn time_of_day(at: SystemTime) -> String {
    // Windows counts tenths of a microsecond from the year 1601
    let since = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64 / 100) + 116_444_736_000_000_000;
    let file = FILETIME { dwLowDateTime: since as u32, dwHighDateTime: (since >> 32) as u32 };
    let (mut utc, mut local, mut text) = (SYSTEMTIME::default(), SYSTEMTIME::default(), [0; 32]);
    let written = unsafe {
        let _ = FileTimeToSystemTime(&file, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut text))
    };
    // it counts the zero at the end as well
    String::from_utf16_lossy(&text[..(written.max(1) - 1) as usize])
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
    fn short_lengths_have_tenths() {
        assert_eq!(length(9.245), "9.2 s");
        assert_eq!(length(59.94), "59.9 s");
        assert_eq!(length(59.96), "0:59");
        assert_eq!(length(65.0), "1:05");
    }
}
