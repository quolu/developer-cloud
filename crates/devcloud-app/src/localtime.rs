//! Local wall-clock text for log lines ("YYYY-MM-DD HH:MM:SS"), without a date/time dependency.

/// Civil date-time of Unix seconds in UTC (days-from-civil inverse, proleptic Gregorian).
pub fn utc_parts(ts: u64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, rem) = ((ts / 86400) as i64, (ts % 86400) as u32);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(unix)]
fn local_parts(ts: u64) -> Option<(i64, u32, u32, u32, u32, u32)> {
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() { return None; }
    Some((tm.tm_year as i64 + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32))
}

#[cfg(windows)]
fn local_parts(ts: u64) -> Option<(i64, u32, u32, u32, u32, u32)> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (ts + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 { return None; }
    }
    Some((local.wYear as i64, local.wMonth as u32, local.wDay as u32, local.wHour as u32, local.wMinute as u32, local.wSecond as u32))
}

pub fn stamp(ts: u64) -> String {
    let (y, mo, d, h, mi, s) = local_parts(ts).unwrap_or_else(|| utc_parts(ts));
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utc_parts_known_instants() {
        assert_eq!(utc_parts(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_parts(1_797_580_431), (2026, 12, 18, 7, 53, 51));
        assert_eq!(utc_parts(951_782_399), (2000, 2, 28, 23, 59, 59));
        assert_eq!(utc_parts(951_782_400), (2000, 2, 29, 0, 0, 0));
    }
    #[test]
    fn stamp_has_the_documented_shape() {
        let s = stamp(1_797_580_431);
        assert_eq!((s.len(), &s[4..5], &s[10..11], &s[13..14]), (19, "-", " ", ":"));
    }
}
