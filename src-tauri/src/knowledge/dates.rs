//! 날짜 계산 (YYYY-MM-DD ↔ 1970-01-01부터 지난 날수). 외부 크레이트 없이 그레고리력만 다룬다.

use std::time::{SystemTime, UNIX_EPOCH};

/// 1970-01-01부터 날수 → (연, 월, 일)
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (연, 월, 일) → 1970-01-01부터 날수
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn parse(s: &str) -> Option<i64> {
    let mut it = s.trim().splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // 2월 30일 같은 없는 날짜를 거른다
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

pub fn format(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// 오늘 (UTC 기준 날수)
pub fn today() -> i64 {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    secs.div_euclid(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_validation() {
        assert_eq!(parse("1970-01-01"), Some(0));
        let d = parse("2026-11-10").unwrap();
        assert_eq!(format(d), "2026-11-10");
        assert_eq!(parse("2024-02-29").map(format).as_deref(), Some("2024-02-29"));
        assert_eq!(parse("2025-02-29"), None);
        assert_eq!(parse("2026-13-01"), None);
        assert_eq!(parse("어제"), None);
    }
}
