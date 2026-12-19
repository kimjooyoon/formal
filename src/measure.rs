//! `measure`: what a repository measures of itself, next to what is published. Both are measured now, one right after
//! the other: a number from another day says as much about the computer as about the code.
//!
//! A measurement is a test with `#[ignore = "a measurement"]` that prints `measured NAME NUMBER UNIT`. Less is better.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::{Result, near, output};

/// A change smaller than this part of the number is noise.
const NOISE: f32 = 0.25;

/// Runs those whose name has this in it, with the neighbours as they are, and at this commit with those that it wants.
pub fn measure(name: &str, commit: &str) -> Result<String> {
    let old = Path::new("target/measured");
    fs::create_dir_all(old)?;
    let git = |args: &[&str]| output(Command::new("git").args(args));
    // (the folder keeps its build, so that only what is new in this commit is compiled)
    if fs::read_dir(old)?.next().is_none() {
        git(&["clone", "-q", "--shared", "--no-checkout", ".", "target/measured"])?;
    }
    let commit = git(&["rev-parse", commit])?;
    git(&["-C", "target/measured", "checkout", "-q", "--force", &commit])?;
    // (one after the other, so that none slows another one down)
    let args = ["test", "--release", name, "--", "--ignored", "--nocapture", "--test-threads=1"];
    let before: BTreeMap<String, f32> =
        near::said(Some(old), &args)?.lines().filter_map(number).map(|(name, value, _)| (name.into(), value)).collect();
    let now = near::said(None, &args)?;
    let lines = now.lines().filter_map(number).map(|(name, value, unit)| compare(name, value, unit, before.get(name)));
    let lines: Vec<String> = lines.collect();
    if lines.is_empty() { Err("nothing is measured here by that name".into()) } else { Ok(lines.join("\n")) }
}

/// (the test runner writes its own words before it in the same line)
fn number(line: &str) -> Option<(&str, f32, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

fn compare(name: &str, value: f32, unit: &str, before: Option<&f32>) -> String {
    let Some(before) = before else { return format!("{name}: {value} {unit}, new") };
    let verdict = match value - before {
        change if change.abs() <= before.abs() * NOISE => "as before",
        change if change < 0.0 => "better",
        _ => "WORSE",
    };
    format!("{name}: {value} {unit}, {verdict} ({before})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some(&10.0));
        assert_eq!((verdict(5.0).as_str(), verdict(13.0).as_str()), ("a: 5 ms, better (10)", "a: 13 ms, WORSE (10)"));
        assert!(verdict(12.0).contains("as before") && compare("a", 1.0, "ms", None).ends_with("new"));
    }
}
