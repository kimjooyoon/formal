use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::Path;

use crate::{Result, git, near};

pub const MARK: &str = "#[ignore = \"a measurement\"]";
const NOISE: f32 = 0.25;

const SHOWN: usize = 3;
const LONG: usize = 200;
const AROUND: usize = 50;

pub fn measure(name: &str, commit: &str) -> Result<String> {
    let old = Path::new("target/measured");
    fs::create_dir_all(old)?;
    let git = |args: &[&str]| git(Path::new("."), args);
    if fs::read_dir(old)?.next().is_none() {
        git(&["clone", "-q", "--shared", "--no-checkout", ".", "target/measured"])?;
    }
    let commit = git(&["rev-parse", commit])?;
    git(&["-C", "target/measured", "checkout", "-q", "--force", &commit])?;
    let args = ["test", "--release", name, "--", "--ignored", "--nocapture", "--test-threads=1"];
    let then = near::said(Some(old), &args)?;
    let now = near::said(None, &args)?;
    comparison(&then, &now)
}

fn missing<'a>(kind: &str, remaining: impl Iterator<Item = (&'a str, usize)>) -> Option<String> {
    let mut total = 0;
    let mut examples = Vec::new();
    for (name, n) in remaining.filter(|(_, n)| *n != 0) {
        total += n;
        if examples.len() < SHOWN {
            examples.push(format!("{name} ({n})"));
        }
    }
    (total > 0).then(|| format!("{kind}: {total} missing [{}]", examples.join(", ")))
}

fn comparison(then: &str, now: &str) -> Result<String> {
    #[derive(Default)]
    struct Entry<'a> {
        baseline: Option<(f32, &'a str)>,
        old: usize,
        new: usize,
        index: usize,
    }
    let mut metrics = BTreeMap::<&str, Entry>::new();
    for (name, value, unit) in then.lines().filter_map(number) {
        let entry = metrics.entry(name).or_default();
        entry.old += 1;
        entry.baseline.get_or_insert((value, unit));
    }
    let mut lines = Vec::new();
    for (name, value, unit) in now.lines().filter_map(number) {
        let entry = metrics.entry(name).or_default();
        entry.new += 1;
        if entry.new == 1 {
            entry.index = lines.len();
            lines.push(compare(name, value, unit, entry.baseline));
        }
    }
    for (name, e) in &metrics {
        if e.old > 1 || e.new > 1 {
            let warning = format!("{name}: duplicate (before {}, now {})", e.old, e.new);
            if e.new == 0 {
                lines.push(warning);
            } else {
                lines[e.index] = warning;
            }
        }
    }
    lines.extend(missing("metrics", metrics.iter().map(|(&name, e)| (name, e.old.saturating_sub(e.new)))));
    drop(metrics);
    lines.extend(answers(then, now));
    if lines.is_empty() { Err("nothing is measured here by that name".into()) } else { Ok(lines.join("\n")) }
}

fn number(line: &str) -> Option<(&str, f32, &str)> {
    metric(line)
}

pub(crate) fn metric<T: std::str::FromStr>(line: &str) -> Option<(&str, T, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

fn answers(then: &str, now: &str) -> Vec<String> {
    let all = |said| str::lines(said).filter_map(|line| line.split_once("answered ")?.1.split_once(" = "));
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
    let absent = missing("answers", before.iter().map(|(&q, values)| (q, values.len())));
    if same + new + others.len() == 0 {
        return absent.into_iter().collect();
    }
    let show = |(question, then, now): &(&str, &str, &str)| {
        let start = then.chars().zip(now.chars()).take_while(|(then, now)| then == now).count().saturating_sub(AROUND);
        let part = |answer: &str| answer.chars().skip(start).take(LONG).collect::<String>();
        format!("{question}\n  then: {}\n  now:  {}", part(then), part(now))
    };
    let count = format!("answers: {same} the same, {} OTHERS, {new} new", others.len());
    let more: Vec<&str> = others.iter().skip(SHOWN).map(|(question, ..)| *question).collect();
    let more = (!more.is_empty()).then(|| format!("and {}", more.join(", ")));
    std::iter::once(count).chain(others.iter().take(SHOWN).map(show)).chain(more).chain(absent).collect()
}

fn compare(name: &str, value: f32, unit: &str, before: Option<(f32, &str)>) -> String {
    let Some((before, previous_unit)) = before else { return format!("{name}: {value} {unit}, new") };
    if unit != previous_unit {
        return format!("{name}: {value} {unit}, unit changed ({before} {previous_unit})");
    }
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
        let shown = [
            "answers: 2 the same, 1 OTHERS, 2 new".into(),
            format!("audit\n  then: {end}5\n  now:  {end}6"),
            "answers: 1 missing [gone (1)]".into(),
        ];
        assert_eq!(
            (answers(&then, &now), answers(&then, "measured a 5 ms")),
            (shown.to_vec(), vec!["answers: 4 missing [audit (1), gone (1), next (2)]".into()])
        );
        let many = |answer| (0..SHOWN + 2).map(|n| format!("answered q{n} = {answer}\n")).collect::<String>();
        assert_eq!(answers(&many(1), &many(2)).pop(), Some(format!("and q{}, q{}", SHOWN, SHOWN + 1)));
    }

    #[test]
    fn missing_and_ambiguous_measurements_have_no_verdict() {
        let then = "measured time 2 ms\nmeasured rss 40 bytes\nanswered q = yes\nanswered q = yes";
        let now = "measured time 1500 us\nanswered q = yes";
        assert_eq!(
            comparison(then, now).unwrap(),
            "time: 1500 us, unit changed (2 ms)\nmetrics: 1 missing [rss (1)]\nanswers: 1 the same, 0 OTHERS, 0 new\nanswers: 1 missing [q (1)]"
        );
        assert_eq!(comparison(then, "").unwrap(), "metrics: 2 missing [rss (1), time (1)]\nanswers: 2 missing [q (2)]");
        assert_eq!(comparison("", now).unwrap(), "time: 1500 us, new\nanswers: 0 the same, 0 OTHERS, 1 new");
        let duplicate = "measured time 2 ms\nmeasured time 3 ms";
        assert_eq!(
            comparison(duplicate, "measured time 3 ms").unwrap(),
            "time: duplicate (before 2, now 1)\nmetrics: 1 missing [time (1)]"
        );
        assert_eq!(
            comparison(duplicate, "").unwrap(),
            "time: duplicate (before 2, now 0)\nmetrics: 2 missing [time (2)]"
        );
        assert_eq!(comparison("", duplicate).unwrap(), "time: duplicate (before 0, now 2)");
        assert_eq!(
            comparison("measured a 4 ms\nmeasured b 4 ms", "measured b 3 ms\nmeasured a 5 ms").unwrap(),
            "b: 3 ms, as before (4)\na: 5 ms, as before (4)"
        );
    }

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some((10.0, "ms")));
        assert_eq!((verdict(5.0).as_str(), verdict(13.0).as_str()), ("a: 5 ms, better (10)", "a: 13 ms, WORSE (10)"));
        assert!(verdict(12.0).contains("as before") && compare("a", 1.0, "ms", None).ends_with("new"));
    }

    // The most memory that this process ever took, in KiB.
    fn peak() -> i64 {
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut i64) -> i32;
        }
        let mut usage = [0; 32];
        assert_eq!(unsafe { getrusage(0, usage.as_mut_ptr()) }, 0);
        usage[4] / if cfg!(target_os = "macos") { 1024 } else { 1 }
    }

    const ROUNDS: usize = 10;

    // Half are numbers, of which each 20th has another unit now, and half are answers.
    fn compare_lines(lines: usize, percent: usize) {
        let half = lines / 2;
        let gone = half * percent / 100;
        let said = |from: usize, unit: &str| -> String {
            let metric = |n| format!("measured m{n} 2 {}\n", if n % 20 == 19 { unit } else { "ms" });
            (from..half).map(metric).chain((from..half).map(|n| format!("answered q{n} = {n}\n"))).collect()
        };
        let (then, now) = (said(0, "ms"), said(gone, "us"));
        let mut times = Vec::new();
        let mut shown = String::new();
        for _ in 0..ROUNDS {
            let start = std::time::Instant::now();
            shown = comparison(&then, &now).unwrap();
            times.push(start.elapsed().as_micros());
        }
        times.sort_unstable();
        let count = |text: &str| shown.lines().filter(|line| line.contains(text)).count();
        let changed = (gone..half).filter(|n| n % 20 == 19).count();
        let missing = |kind| usize::from(gone == 0 || shown.contains(&format!("{kind}: {gone} missing [")));
        let is_wrong = [count("unit changed") != changed, count("as before") != half - gone - changed];
        let wrong = is_wrong.iter().filter(|wrong| **wrong).count() + 2 - missing("metrics") - missing("answers");
        let name = format!("compare.{lines}.{percent}");
        println!("measured {name}.median {} us", (times[ROUNDS / 2 - 1] + times[ROUNDS / 2]) / 2);
        println!("measured {name}.peak {} KiB/process", peak());
        println!("measured {name}.said {} bytes", shown.len());
        println!("measured {name}.wrong {wrong} verdicts");
        assert_eq!(wrong, 0);
    }

    #[test]
    #[ignore = "a measurement"]
    fn comparisons() {
        const CASE: &str = "FORMAL_COMPARE";
        if let Ok(case) = std::env::var(CASE) {
            let (lines, percent) = case.split_once(' ').unwrap();
            return compare_lines(lines.parse().unwrap(), percent.parse().unwrap());
        }
        // Each in a process of its own: the most memory of a process never sinks.
        for lines in [2_000, 100_000] {
            for percent in [0, 10, 100] {
                let mut case = std::process::Command::new(std::env::current_exe().unwrap());
                case.args(["measure::tests::comparisons", "--exact", "--ignored", "--nocapture"]);
                let said = crate::output(case.env(CASE, format!("{lines} {percent}"))).unwrap();
                said.lines()
                    .filter_map(|line| line.find("measured ").map(|at| &line[at..]))
                    .filter(|line| number(line).is_some())
                    .for_each(|line| println!("{line}"));
            }
        }
    }
}
