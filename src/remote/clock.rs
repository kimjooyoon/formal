use serde_json::Value;

fn number(field: &[u8]) -> Option<u64> {
    field.iter().try_fold(0, |n, &byte| byte.is_ascii_digit().then(|| n * 10 + u64::from(byte - b'0')))
}

fn timestamp(value: &Value) -> Option<u64> {
    let s = value.as_str()?.as_bytes();
    if s.len() != 20 || [s[4], s[7], s[10], s[13], s[16], s[19]] != *b"--T::Z" {
        return None;
    }
    let year = number(&s[..4])?;
    let prior = year.checked_sub(1)?;
    let month = usize::try_from(number(&s[5..7])?).ok()?.checked_sub(1)?;
    let day = number(&s[8..10])?;
    let hour = number(&s[11..13])?;
    let minute = number(&s[14..16])?;
    let second = number(&s[17..19])?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let months = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if day == 0 || day > *months.get(month)? || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let days = prior * 365 + prior / 4 - prior / 100 + prior / 400 + months[..month].iter().sum::<u64>() + day - 1;
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

pub(crate) fn seconds(start: &Value, end: &Value) -> u64 {
    match (timestamp(start), timestamp(end)) {
        (Some(a), Some(b)) => b.saturating_sub(a),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn elapsed_seconds_across_calendar_boundaries() {
        for (start, end, elapsed) in [
            ("2025-07-01T11:59:58Z", "2025-07-01T12:01:01Z", 63),
            ("2025-04-30T23:59:59Z", "2025-05-01T00:00:01Z", 2),
            ("2025-12-31T23:59:59Z", "2026-01-01T00:00:00Z", 1),
            ("2024-02-29T00:00:00Z", "2024-03-01T00:00:00Z", 86400),
            ("1900-02-28T00:00:00Z", "1900-03-01T00:00:00Z", 86400),
            ("2000-02-28T00:00:00Z", "2000-03-01T00:00:00Z", 172800),
            ("2000-01-01T00:00:00Z", "2400-01-01T00:00:00Z", 146097u64 * 86400),
            ("0001-01-01T00:00:00Z", "9999-12-31T23:59:59Z", 315_537_897_599),
        ] {
            let (a, b) = (json!(start), json!(end));
            assert_eq!(seconds(&a, &b), elapsed);
            assert_eq!(seconds(&b, &a), 0);
            assert_eq!(seconds(&a, &a), 0);
        }
    }

    #[test]
    fn rejects_invalid_dates_and_non_utc_or_incomplete_values() {
        let early = json!("0001-01-01T00:00:00Z");
        let late = json!("9999-12-31T23:59:59Z");
        for invalid in [
            Value::Null,
            json!(0),
            json!(true),
            json!("0000-01-01T00:00:00Z"),
            json!("2025-00-01T00:00:00Z"),
            json!("2025-13-01T00:00:00Z"),
            json!("2025-01-00T00:00:00Z"),
            json!("2025-04-31T00:00:00Z"),
            json!("2025-02-29T00:00:00Z"),
            json!("2100-02-29T00:00:00Z"),
            json!("2024-02-30T00:00:00Z"),
            json!("2024-02-29T24:00:00Z"),
            json!("2024-02-29T00:60:00Z"),
            json!("2024-02-29T00:00:60Z"),
            json!("2024-02-29T00:00"),
            json!("2024-02-29T00:00:00"),
            json!("2024-02-29T00:00:00z"),
            json!("2024-02-29T00:00:00.0Z"),
            json!("2024-02-29T00:00:00+00:00"),
            json!("2024-02-29T00:00:00Z\n"),
            json!("2024-02-29 00:00:00Z"),
            json!("2024-02-29T+1:00:00Z"),
            json!("2024-02-29T00:00:\u{e9}Z"),
        ] {
            assert_eq!(seconds(&early, &invalid), 0);
            assert_eq!(seconds(&invalid, &late), 0);
        }
    }
}
