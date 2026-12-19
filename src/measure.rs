//! `measure`: what a repository measures of itself, next to what is published. Both are measured now, one right after
//! the other: a number from another day says as much about the computer as about the code.
//!
//! A measurement is a test with `#[ignore = "a measurement"]` that prints `measured NAME NUMBER UNIT`. Less is better.
//! One that prints `answered QUESTION = ANSWER` shows whether both versions say the same.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::Path;

use crate::{Result, git, near};

/// What a measurement has above it.
pub const MARK: &str = "#[ignore = \"a measurement\"]";
/// A change smaller than this part of the number is noise.
const NOISE: f32 = 0.25;

/// How many different answers are shown, how much of each, and how much of that is still the same.
const SHOWN: usize = 3;
const LONG: usize = 200;
const AROUND: usize = 50;

/// Runs those whose name has this in it, with the neighbours as they are, and at this commit with those that it wants.
pub fn measure(name: &str, commit: &str) -> Result<String> {
    let old = Path::new("target/measured");
    fs::create_dir_all(old)?;
    let git = |args: &[&str]| git(Path::new("."), args);
    // (the folder keeps its build, so that only what is new in this commit is compiled)
    if fs::read_dir(old)?.next().is_none() {
        git(&["clone", "-q", "--shared", "--no-checkout", ".", "target/measured"])?;
    }
    let commit = git(&["rev-parse", commit])?;
    git(&["-C", "target/measured", "checkout", "-q", "--force", &commit])?;
    // (one after the other, so that none slows another one down)
    let args = ["test", "--release", name, "--", "--ignored", "--nocapture", "--test-threads=1"];
    let then = near::said(Some(old), &args)?;
    let before: BTreeMap<&str, f32> = then.lines().filter_map(number).map(|(name, value, _)| (name, value)).collect();
    let now = near::said(None, &args)?;
    let lines = now.lines().filter_map(number).map(|(name, value, unit)| compare(name, value, unit, before.get(name)));
    let lines: Vec<String> = lines.chain(answers(&then, &now)).collect();
    if lines.is_empty() { Err("nothing is measured here by that name".into()) } else { Ok(lines.join("\n")) }
}

/// (the test runner writes its own words before it in the same line)
fn number(line: &str) -> Option<(&str, f32, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

/// What both answered to the same questions: how many answers are others, and the first of these, from where they differ.
fn answers(then: &str, now: &str) -> Vec<String> {
    let all = |said| str::lines(said).filter_map(|line| line.split_once("answered ")?.1.split_once(" = "));
    // (the answers to a question that is asked again, in their order)
    let mut before: BTreeMap<&str, VecDeque<&str>> = BTreeMap::new();
    all(then).for_each(|(question, answer)| before.entry(question).or_default().push_back(answer));
    let (mut same, mut new, mut others) = (0, 0, Vec::new());
    for (question, now) in all(now) {
        match before.get_mut(question).and_then(VecDeque::pop_front) {
            None => new += 1,
            Some(then) if then == now => same += 1,
            Some(then) => others.push((question, then, now)),
        }
    }
    if same + new + others.len() == 0 {
        return Vec::new();
    }
    let show = |(question, then, now): &(&str, &str, &str)| {
        let start = then.chars().zip(now.chars()).take_while(|(then, now)| then == now).count().saturating_sub(AROUND);
        let part = |answer: &str| answer.chars().skip(start).take(LONG).collect::<String>();
        format!("{question}\n  then: {}\n  now:  {}", part(then), part(now))
    };
    let count = format!("answers: {same} the same, {} OTHERS, {new} new", others.len());
    let more: Vec<&str> = others.iter().skip(SHOWN).map(|(question, ..)| *question).collect();
    let more = (!more.is_empty()).then(|| format!("and {}", more.join(", ")));
    std::iter::once(count).chain(others.iter().take(SHOWN).map(show)).chain(more).collect()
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
    fn other_answers_are_shown() {
        let same = "x".repeat(300);
        let then = format!(
            "test a ... answered audit = {same}5\nanswered next = a = b\nanswered gone = 1\nanswered next = c\n"
        );
        let now = format!(
            "test a ... answered audit = {same}6\nanswered next = a = b\nanswered more = 1\nanswered most = 1\nanswered next = c\n"
        );
        let end = &same[..AROUND];
        let shown = ["answers: 2 the same, 1 OTHERS, 2 new".into(), format!("audit\n  then: {end}5\n  now:  {end}6")];
        assert_eq!((answers(&then, &now), answers(&then, "measured a 5 ms")), (shown.to_vec(), vec![]));
        let many = |answer| (0..SHOWN + 2).map(|n| format!("answered q{n} = {answer}\n")).collect::<String>();
        assert_eq!(answers(&many(1), &many(2)).pop(), Some(format!("and q{}, q{}", SHOWN, SHOWN + 1)));
    }

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some(&10.0));
        assert_eq!((verdict(5.0).as_str(), verdict(13.0).as_str()), ("a: 5 ms, better (10)", "a: 13 ms, WORSE (10)"));
        assert!(verdict(12.0).contains("as before") && compare("a", 1.0, "ms", None).ends_with("new"));
    }
}
