//! Local digest times using the bundled time-zone database, as in cloud/src/core/schedule.ts.
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use super::text::{js_trim, utf16_len};

pub const MAX_TIMES: usize = 4;

pub fn parse_times(input: &str) -> Option<Vec<String>> {
    let parts: Vec<_> = input
        .split(|c| {
            c == ','
                || matches!(c,
                '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
                '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' |
                '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
        })
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() || parts.len() > MAX_TIMES {
        return None;
    }
    let mut times = Vec::new();
    for part in parts {
        let (hour, minute) = part.split_once(':')?;
        if !(1..=2).contains(&hour.len())
            || minute.len() != 2
            || !hour.bytes().all(|b| b.is_ascii_digit())
            || !minute.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let hour: u32 = hour.parse().ok()?;
        let minute: u32 = minute.parse().ok()?;
        if hour > 23 || minute > 59 {
            return None;
        }
        times.push(format!("{hour:02}:{minute:02}"));
    }
    times.sort();
    times.dedup();
    Some(times)
}

pub fn valid_time_zone(tz: &str) -> bool {
    !tz.is_empty() && utf16_len(tz) <= 64 && TimeZone::get(tz).is_ok()
}

fn offset(ms: i64, tz: &TimeZone) -> Option<i64> {
    let instant = Timestamp::from_millisecond(ms).ok()?;
    Some(i64::from(tz.to_offset(instant).seconds()) * 1000)
}

// Date.UTC carries overflowing calendar and time fields, and maps years 0 to 99 to 1900 to 1999.
fn utc_ms(y: i32, m: u32, d: u32, h: u32, min: u32) -> Option<i64> {
    let year = i64::from(if (0..=99).contains(&y) { y + 1900 } else { y });
    let month = i64::from(m) - 1;
    let date = Date::new(
        (year + month.div_euclid(12)).try_into().ok()?,
        (month.rem_euclid(12) + 1).try_into().ok()?,
        1,
    )
    .ok()?;
    let base = TimeZone::UTC
        .to_timestamp(date.at(0, 0, 0, 0))
        .ok()?
        .as_millisecond();
    base.checked_add((i64::from(d) - 1) * 86_400_000)?
        .checked_add(i64::from(h) * 3_600_000)?
        .checked_add(i64::from(min) * 60_000)
}

pub fn local_to_utc(y: i32, m: u32, d: u32, h: u32, min: u32, tz: &str) -> Option<i64> {
    let tz = TimeZone::get(tz).ok()?;
    let guess = utc_ms(y, m, d, h, min)?;
    let first = guess.checked_sub(offset(guess, &tz)?)?;
    guess.checked_sub(offset(first, &tz)?)
}

pub fn next_occurrence(after: i64, tz: &str, times: &[String]) -> Option<i64> {
    let zone = TimeZone::get(tz).ok()?;
    let today = zone.to_datetime(Timestamp::from_millisecond(after).ok()?);
    for day in 0..3 {
        let midnight = utc_ms(
            i32::from(today.year()),
            today.month() as u32,
            today.day() as u32 + day,
            0,
            0,
        )?;
        let date = TimeZone::UTC.to_datetime(Timestamp::from_millisecond(midnight).ok()?);
        let mut best = None;
        for time in times {
            let mut parts = time.split(':');
            let Some((hour, minute)) = parts.next().and_then(|h| {
                Some((
                    js_trim(h).parse::<u32>().ok()?,
                    js_trim(parts.next()?).parse::<u32>().ok()?,
                ))
            }) else {
                continue;
            };
            if let Some(at) = local_to_utc(
                i32::from(date.year()),
                date.month() as u32,
                date.day() as u32,
                hour,
                minute,
                tz,
            ) && at > after
                && best.is_none_or(|previous| at < previous)
            {
                best = Some(at);
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

pub fn local_label(ms: i64, tz: &str) -> Option<String> {
    let zone = TimeZone::get(tz).ok()?;
    let local = zone.to_datetime(Timestamp::from_millisecond(ms).ok()?);
    Some(local.strftime("%A %H:%M").to_string())
}
