//! `measure`: what a repository measures of itself, next to what it was the last time and the first time.
//!
//! A measurement is a test with `#[ignore = "a measurement"]` that prints `measured NAME NUMBER UNIT`. Less is better.

use crate::{Result, near, record};

/// A change smaller than this part of the number is noise.
const NOISE: f32 = 0.1;

/// Runs those whose name has this in it.
pub fn measure(name: &str) -> Result<String> {
    // (one after the other, so that none slows another one down)
    let said = near::said(&["test", "--release", name, "--", "--ignored", "--nocapture", "--test-threads=1"])?;
    let here = std::env::current_dir()?;
    let repository = here.file_name().unwrap_or_default().to_string_lossy();
    let mut lines = Vec::new();
    for (name, value, unit) in said.lines().filter_map(number) {
        lines.push(compare(name, value, unit, record::measured(&repository, name, value)?));
    }
    if lines.is_empty() { Err("nothing is measured here by that name".into()) } else { Ok(lines.join("\n")) }
}

/// (the test runner writes its own words before it in the same line)
fn number(line: &str) -> Option<(&str, f32, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

fn compare(name: &str, value: f32, unit: &str, before: Option<(f32, f32)>) -> String {
    let Some((first, last)) = before else { return format!("{name}: {value} {unit}, the first time") };
    let verdict = match value - last {
        change if change.abs() <= last.abs() * NOISE => "as before",
        change if change < 0.0 => "better",
        _ => "WORSE",
    };
    format!("{name}: {value} {unit}, {verdict} (last {last}, first {first})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some((90.0, 10.0)));
        assert_eq!(verdict(5.0), "a: 5 ms, better (last 10, first 90)");
        assert!(verdict(10.9).contains("as before") && verdict(12.0).contains("WORSE"));
    }
}
