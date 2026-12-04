use gitnotify::core::schedule::{
    local_label, local_to_utc, next_occurrence, parse_times, valid_time_zone,
};
use gitnotify::core::time::parse_iso_ms;

fn ms(iso: &str) -> i64 {
    parse_iso_ms(iso).unwrap()
}

fn times(input: &[&str]) -> Vec<String> {
    input.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn parses_and_normalises_times_refusing_nonsense() {
    assert_eq!(parse_times("21:00, 9:00"), Some(times(&["09:00", "21:00"])));
    assert_eq!(parse_times("09:00 09:00"), Some(times(&["09:00"])));
    assert_eq!(parse_times("25:00"), None);
    assert_eq!(parse_times("9am"), None);
    assert_eq!(parse_times("1:00,2:00,3:00,4:00,5:00"), None);
    assert!(valid_time_zone("Etc/GMT-5"));
    assert!(!valid_time_zone("Mars/Olympus"));
}

#[test]
fn local_times_follow_whole_and_half_hour_offsets() {
    let start = ms("2026-09-24T00:00:00.000Z");
    let slots = times(&["09:00", "21:00"]);
    let first = next_occurrence(start, "Etc/GMT-5", &slots).unwrap();
    assert_eq!(first, ms("2026-09-24T04:00:00.000Z"));
    assert_eq!(
        next_occurrence(first, "Etc/GMT-5", &slots),
        Some(ms("2026-09-24T16:00:00.000Z"))
    );
    assert_eq!(
        next_occurrence(start, "Asia/Kolkata", &slots),
        Some(ms("2026-09-24T03:30:00.000Z"))
    );
    assert_eq!(
        next_occurrence(ms("2026-09-24T18:00:00.000Z"), "Asia/Kolkata", &slots),
        Some(ms("2026-09-25T03:30:00.000Z"))
    );
}

#[test]
fn follows_daylight_saving_and_the_skipped_time_gap() {
    let slots = times(&["09:00"]);
    let first = next_occurrence(ms("2026-10-24T00:00:00.000Z"), "Europe/London", &slots).unwrap();
    assert_eq!(first, ms("2026-10-24T08:00:00.000Z"));
    assert_eq!(
        next_occurrence(first, "Europe/London", &slots),
        Some(ms("2026-10-25T09:00:00.000Z"))
    );
    assert_eq!(
        local_to_utc(2026, 3, 29, 1, 30, "Europe/London"),
        Some(ms("2026-03-29T01:30:00.000Z"))
    );
}

#[test]
fn crosses_a_month_and_year_end() {
    assert_eq!(
        next_occurrence(
            ms("2026-12-31T23:00:00.000Z"),
            "Etc/GMT-5",
            &times(&["09:00"])
        ),
        Some(ms("2027-01-01T04:00:00.000Z"))
    );
}

#[test]
fn local_label_is_weekday_and_time() {
    assert_eq!(
        local_label(1_790_251_200_000, "Australia/Sydney"),
        Some("Thursday 22:00".into())
    );
    assert_eq!(local_label(0, "Mars/Olympus"), None);
}
