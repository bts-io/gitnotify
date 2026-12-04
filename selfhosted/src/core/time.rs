//! GitHub's ECMAScript ISO date strings, with a supplied clock elsewhere in core.

pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let mut input = s.as_bytes();
    let year = match input.first()? {
        b'+' | b'-' => {
            let negative = input[0] == b'-';
            input = &input[1..];
            let year = digits(&mut input, 6)?;
            if negative && year == 0 {
                return None;
            }
            if negative { -year } else { year }
        }
        _ => digits(&mut input, 4)?,
    };
    let month = if take(&mut input, b'-') {
        digits(&mut input, 2)?
    } else {
        1
    };
    let day = if take(&mut input, b'-') {
        digits(&mut input, 2)?
    } else {
        1
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let length = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if !(1..=length).contains(&day) {
        return None;
    }
    let (mut hour, mut minute, mut second, mut ms, mut offset) = (0, 0, 0, 0, 0);
    if take(&mut input, b'T') {
        hour = digits(&mut input, 2)?;
        if !take(&mut input, b':') {
            return None;
        }
        minute = digits(&mut input, 2)?;
        if take(&mut input, b':') {
            second = digits(&mut input, 2)?;
        }
        if take(&mut input, b'.') {
            let count = input.iter().take_while(|b| b.is_ascii_digit()).count();
            if count == 0 {
                return None;
            }
            ms = input[..count]
                .iter()
                .map(|b| i64::from(b - b'0'))
                .chain(std::iter::repeat(0))
                .take(3)
                .fold(0, |v, digit| v * 10 + digit);
            input = &input[count..];
        }
        if hour > 24
            || minute > 59
            || second > 59
            || (hour == 24 && (minute != 0 || second != 0 || ms != 0))
        {
            return None;
        }
        if !take(&mut input, b'Z') && matches!(input.first(), Some(b'+' | b'-')) {
            let negative = input[0] == b'-';
            input = &input[1..];
            let h = digits(&mut input, 2)?;
            if !take(&mut input, b':') {
                return None;
            }
            let m = digits(&mut input, 2)?;
            if h > 23 || m > 59 {
                return None;
            }
            offset = (h * 60 + m) * 60_000 * if negative { -1 } else { 1 };
        }
    }
    if !input.is_empty() {
        return None;
    }
    // Howard Hinnant's days_from_civil, with the Unix epoch as day zero.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let result =
        days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1000 + ms - offset;
    (result.abs() <= 8_640_000_000_000_000).then_some(result)
}

fn digits(input: &mut &[u8], n: usize) -> Option<i64> {
    let part = input.get(..n)?;
    if !part.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = part.iter().fold(0, |v, b| v * 10 + i64::from(b - b'0'));
    *input = &input[n..];
    Some(value)
}

fn take(input: &mut &[u8], b: u8) -> bool {
    if input.first() == Some(&b) {
        *input = &input[1..];
        true
    } else {
        false
    }
}
