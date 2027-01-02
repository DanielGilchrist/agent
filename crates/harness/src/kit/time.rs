use std::time::{Duration, SystemTime};

pub(crate) fn elapsed(start: Option<SystemTime>, end: Option<SystemTime>) -> Option<Duration> {
    end?.duration_since(start?).ok()
}

/// A year, month and day of the Gregorian calendar with an hour, minute and
/// second, in UTC. One that doesn't exist, or is before 1970, is no time.
pub(crate) fn utc_time(
    (year, month, day): (i64, i64, i64),
    (hour, minute, second): (u64, u64, u64),
) -> Option<SystemTime> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1970..=9999).contains(&year)
        || !(1..=days_in_month).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = u64::try_from(era * 146_097 + doe - 719_468).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(
        days * 86_400 + hour * 3600 + minute * 60 + second,
    ))
}

/// `2026-11-08T15:55:57.721Z` as a time.
pub(crate) fn parse_time(stamp: &str) -> Option<SystemTime> {
    let stamp = stamp.strip_suffix('Z')?;
    let (date, time) = stamp.split_once('T')?;
    let mut d = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let (clock, fraction) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = clock.split(':').map(str::parse::<u64>);
    let (hour, minute, second) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    let millis: u64 = format!("{fraction:0<3}")[..3].parse().ok()?;
    let whole = utc_time((year, month, day), (hour, minute, second))?;
    Some(whole + Duration::from_millis(millis))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_or_time_that_does_not_exist_is_no_time() {
        for (date, time) in [
            ((2026, 2, 29), (0, 0, 0)),
            ((2100, 2, 29), (0, 0, 0)),
            ((2026, 4, 31), (0, 0, 0)),
            ((2026, 12, 32), (0, 0, 0)),
            ((2026, 1, 0), (0, 0, 0)),
            ((2026, 0, 1), (0, 0, 0)),
            ((2026, 13, 1), (0, 0, 0)),
            ((1969, 12, 31), (0, 0, 0)),
            ((i64::MAX, 1, 1), (0, 0, 0)),
            ((i64::MIN, 1, 1), (0, 0, 0)),
            ((2026, 1, 1), (24, 0, 0)),
            ((2026, 1, 1), (0, 60, 0)),
            ((2026, 1, 1), (0, 0, 60)),
            ((2026, 1, 1), (u64::MAX, 0, 0)),
        ] {
            assert_eq!(utc_time(date, time), None, "{date:?} {time:?}");
        }
        let leap = SystemTime::UNIX_EPOCH + Duration::from_secs(951_868_799);
        assert_eq!(utc_time((2000, 2, 29), (23, 59, 59)), Some(leap));
    }
}
