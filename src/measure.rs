use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::{Result, digest, git, near, ship, write};

pub const MARK: &str = "#[ignore = \"a measurement\"]";
const NOISE: f32 = 0.25;

const SHOWN: usize = 3;
const LONG: usize = 200;
const AROUND: usize = 50;

const RAW: &str = "target/measures.jsonl";
const KEPT: usize = 100;
const ALONE: &str = "alone";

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
    let near: BTreeMap<_, _> = near::sources(&near::near()?)?.into_values().collect();
    let build = |build: &str, folder: &Path, commit: &str| -> Result<Value> {
        let lock = digest(fs::read(folder.join("Cargo.lock"))?);
        Ok(json!({"build":build,"commit":commit,"lock":lock,"code":ship::own_code(folder)?}))
    };
    let before = build("before", old, &commit)?;
    let mut now = build("now", Path::new("."), &git(&["rev-parse", "HEAD"])?)?;
    now["near"] = json!(near);
    let (mut said, mut runs) = ([Vec::new(), Vec::new()], Vec::new());
    // Each is first once: what gets slower or faster with time does so for both.
    for at in [0, 1, 1, 0] {
        let start = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
        let text = near::said((at == 0).then_some(old), &args)?;
        let mut run = [&before, &now][at].clone();
        run["start"] = json!(start);
        run["said"] = Said(&text).raw();
        runs.push(run);
        said[at].push(text);
    }
    let kept = fs::read_to_string(RAW).unwrap_or_default();
    let new = json!({"args":args,"runs":runs}).to_string();
    let lines: Vec<&str> = kept.lines().chain([new.as_str()]).collect();
    write(Path::new(RAW), lines[lines.len().saturating_sub(KEPT)..].join("\n") + "\n")?;
    let [then, now] = &said;
    comparison(then, now)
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

type Under<'a> = BTreeMap<&'a str, &'a str>;

struct Number<'a> {
    test: &'a str,
    name: Cow<'a, str>,
    value: f32,
    unit: &'a str,
    under: Rc<Under<'a>>,
    said: &'a str,
}

struct Answer<'a> {
    test: &'a str,
    question: Cow<'a, str>,
    answer: &'a str,
    under: Rc<Under<'a>>,
}

enum Item<'a> {
    Number(Number<'a>),
    Answer(Answer<'a>),
}

// Read anew each time: kept apart, the lines would take several times the memory of the text.
#[derive(Clone, Copy)]
struct Said<'a>(&'a str);

// What is measured in another mode has a name of its own.
fn named<'a>(name: &'a str, under: &Under) -> Cow<'a, str> {
    match under.get("mode") {
        Some(mode) if *mode != ALONE => format!("{name} {mode}").into(),
        _ => name.into(),
    }
}

impl<'a> Said<'a> {
    fn items(self) -> impl Iterator<Item = Item<'a>> {
        let (mut test, mut under) = ("", Rc::<Under>::default());
        self.0.lines().filter_map(move |line| {
            let (starts, payload) = payload(line);
            if let Some(name) = starts {
                (test, under) = (name, Rc::default());
            }
            if let Some(new) = conditions(payload) {
                under = Rc::new(new);
                return None;
            }
            if let Some((name, value, unit)) = number(payload) {
                let (name, under) = (named(name, &under), under.clone());
                return Some(Item::Number(Number { test, name, value, unit, under, said: payload }));
            }
            let (question, answer) = payload.split_once("answered ")?.1.split_once(" = ")?;
            let (question, under) = (named(question, &under), under.clone());
            Some(Item::Answer(Answer { test, question, answer, under }))
        })
    }

    fn numbers(self) -> impl Iterator<Item = Number<'a>> {
        self.items().filter_map(|item| if let Item::Number(number) = item { Some(number) } else { None })
    }

    fn answers(self) -> impl Iterator<Item = Answer<'a>> {
        self.items().filter_map(|item| if let Item::Answer(answer) = item { Some(answer) } else { None })
    }

    fn raw(self) -> Value {
        let more = |said: &'a str| said.split(' ').filter_map(|word| word.split_once('=')).collect::<Under>();
        let numbers = self.numbers().map(|n| json!([n.test, n.name, n.value, n.unit, *n.under, more(n.said)]));
        let answers = self.answers().map(|a| json!([a.test, a.question, a.answer, *a.under]));
        json!({"measured":numbers.collect::<Vec<_>>(),"answered":answers.collect::<Vec<_>>()})
    }

    fn alone(self, shared: &Number) -> Option<Number<'a>> {
        let mode = shared.under.get("mode").filter(|mode| **mode != ALONE)?;
        let name = shared.name.strip_suffix(mode)?.trim_end();
        self.numbers().find(|n| n.name == name && n.under.get("mode") == Some(&ALONE))
    }

    fn answered(self, number: &Number) -> Vec<(String, &'a str)> {
        let mode = number.under.get("mode").copied();
        let here = self.answers().filter(|a| a.test == number.test && a.under.get("mode").copied() == mode);
        let plain =
            |question: &str| question.strip_suffix(mode.unwrap_or_default()).unwrap_or(question).trim_end().into();
        here.map(|a| (plain(&a.question), a.answer)).collect()
    }

    // What sharing changes, by the same version: only the mode and the number of processes may differ.
    fn sharing(self, shared: &Number, least: impl Fn(&Number) -> f32, is_unsure: bool) -> Option<String> {
        let alone = self.alone(shared)?;
        let is_free = |key: &str| ["mode", "processes"].contains(&key);
        let answers = self.answered(shared);
        let why = if shared.unit != alone.unit {
            format!("{} there", alone.unit)
        } else if !shared.unit.contains('/') {
            format!("{} of what? say {0}/process or {0}/group", shared.unit)
        } else if let Some(other) = other(&alone.under, &shared.under, is_free) {
            other
        } else if answers.is_empty() {
            "no answers".into()
        } else if is_unsure || answers != self.answered(&alone) {
            "other answers".into()
        } else if least(&alone) <= 0.0 {
            "nothing there".into()
        } else {
            return Some(format!(", {:.2} of {ALONE} ({})", least(shared) / least(&alone), least(&alone)));
        };
        Some(format!(", not compared with {ALONE}: {why}"))
    }
}

fn other(then: &Under, now: &Under, is_free: impl Fn(&str) -> bool) -> Option<String> {
    let keys: BTreeSet<&str> = then.keys().chain(now.keys()).copied().filter(|key| !is_free(key)).collect();
    let key = keys.into_iter().find(|key| then.get(key) != now.get(key))?;
    let of = |under: &Under| under.get(key).map_or("unknown".to_string(), |value| value.to_string());
    Some(format!("{key} {}, not {}", of(now), of(then)))
}

pub(crate) fn payload(line: &str) -> (Option<&str>, &str) {
    match line.strip_prefix("test ").and_then(|line| line.split_once(" ... ")) {
        Some((test, said)) if !said.starts_with("ignored") => (Some(test), said),
        _ => (None, line),
    }
}

pub(crate) fn conditions(payload: &str) -> Option<Under<'_>> {
    payload.strip_prefix("under ")?.split(' ').map(|word| word.split_once('=')).collect()
}

fn comparison(then: &[String], now: &[String]) -> Result<String> {
    #[derive(Default)]
    struct Entry<'a> {
        baseline: Option<Number<'a>>,
        old: usize,
        new: usize,
        index: usize,
    }
    let [olds, news] = [then, now].map(|runs| runs.iter().map(|text| Said(text)).collect::<Vec<_>>());
    let [then, now] = [&olds, &news].map(|runs| runs.first().copied().unwrap_or(Said("")));
    let (answers, mut doubtful) = answers(then, now);
    let (mut unstable, mut unsure) = (Vec::new(), BTreeSet::new());
    for (which, runs) in [("before", &olds), ("now", &news)] {
        for run in runs.iter().skip(1) {
            let (_, tests) = self::answers(runs[0], *run);
            if !tests.is_empty() {
                unstable.push(format!("answers: OTHERS in a repeat of {which}"));
                unsure.extend(tests);
            }
        }
    }
    doubtful.extend(&unsure);
    // The least of all runs: what else the machine does only adds.
    fn least(runs: &[Said]) -> impl Fn(&Number) -> f32 {
        let key = |n: &Number| format!("{} {}", n.unit, n.name);
        let mut least = BTreeMap::<String, f32>::new();
        for n in runs.iter().skip(1).flat_map(|run| run.numbers()) {
            least.entry(key(&n)).and_modify(|v| *v = v.min(n.value)).or_insert(n.value);
        }
        move |n| least.get(&key(n)).map_or(n.value, |v| v.min(n.value))
    }
    let (least_then, least_now) = (least(&olds), least(&news));
    let mut metrics = BTreeMap::<Cow<str>, Entry>::new();
    for number in then.numbers() {
        let entry = metrics.entry(number.name.clone()).or_default();
        entry.old += 1;
        entry.baseline.get_or_insert(number);
    }
    let mut lines = Vec::new();
    for number in now.numbers() {
        let entry = metrics.entry(number.name.clone()).or_default();
        entry.new += 1;
        if entry.new == 1 {
            entry.index = lines.len();
            let before = entry.baseline.as_ref().map(|before| (least_then(before), before.unit));
            let other = entry.baseline.as_ref().and_then(|before| {
                let is_doubtful = doubtful.contains(number.test) || doubtful.contains(before.test);
                other(&before.under, &number.under, |_| false).or(is_doubtful.then(|| "other answers".into()))
            });
            let line = compare(&number.name, least_now(&number), number.unit, before, other);
            let sharing = now.sharing(&number, &least_now, unsure.contains(number.test));
            lines.push(line + &sharing.unwrap_or_default());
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
    lines.extend(missing("metrics", metrics.iter().map(|(name, e)| (&**name, e.old.saturating_sub(e.new)))));
    lines.extend(answers);
    lines.extend(unstable);
    if lines.is_empty() { Err("nothing is measured here by that name".into()) } else { Ok(lines.join("\n")) }
}

fn number(line: &str) -> Option<(&str, f32, &str)> {
    metric(line)
}

pub(crate) fn metric<T: std::str::FromStr>(line: &str) -> Option<(&str, T, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

fn answers<'a>(then: Said<'a>, now: Said<'a>) -> (Vec<String>, BTreeSet<&'a str>) {
    let mut before: BTreeMap<Cow<str>, VecDeque<(&str, &str)>> = BTreeMap::new();
    for a in then.answers() {
        let all = before.entry(a.question).or_insert_with(|| VecDeque::with_capacity(1));
        all.push_back((a.test, a.answer));
    }
    let (mut same, mut new, mut others, mut tests) = (0, 0, Vec::new(), BTreeSet::new());
    for a in now.answers() {
        match before.get_mut(&*a.question).and_then(VecDeque::pop_front) {
            None => new += 1,
            Some((_, then)) if then == a.answer => same += 1,
            Some((test, then)) => {
                others.push((a.question, then, a.answer));
                tests.extend([test, a.test]);
            }
        }
    }
    tests.extend(before.values().flatten().map(|(test, _)| *test));
    let absent = missing("answers", before.iter().map(|(q, values)| (&**q, values.len())));
    if same + new + others.len() == 0 {
        return (absent.into_iter().collect(), tests);
    }
    let show = |(question, then, now): &(Cow<str>, &str, &str)| {
        let start = then.chars().zip(now.chars()).take_while(|(then, now)| then == now).count().saturating_sub(AROUND);
        let part = |answer: &str| answer.chars().skip(start).take(LONG).collect::<String>();
        format!("{question}\n  then: {}\n  now:  {}", part(then), part(now))
    };
    let count = format!("answers: {same} the same, {} OTHERS, {new} new", others.len());
    let more: Vec<&str> = others.iter().skip(SHOWN).map(|(question, ..)| &**question).collect();
    let more = (!more.is_empty()).then(|| format!("and {}", more.join(", ")));
    let lines = std::iter::once(count).chain(others.iter().take(SHOWN).map(show)).chain(more).chain(absent);
    (lines.collect(), tests)
}

fn compare(name: &str, value: f32, unit: &str, before: Option<(f32, &str)>, other: Option<String>) -> String {
    let Some((before, previous_unit)) = before else { return format!("{name}: {value} {unit}, new") };
    if unit != previous_unit {
        return format!("{name}: {value} {unit}, unit changed ({before} {previous_unit})");
    }
    if let Some(other) = other {
        return format!("{name}: {value} {unit}, not compared ({before}): {other}");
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

    fn comparison(then: &str, now: &str) -> Result<String> {
        super::comparison(&[then.into()], &[now.into()])
    }

    fn answers(then: &str, now: &str) -> Vec<String> {
        super::answers(Said(then), Said(now)).0
    }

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

    const ALONE_RUN: &str = "test rss ... under mode=alone processes=4 sessions=4 at_once=1 span=start-to-answer\nmeasured rss 400 KiB/group\nmeasured time 8 ms/request\nanswered q = yes\n";
    const SHARED_RUN: &str = "under mode=shared processes=1 sessions=4 at_once=1 span=start-to-answer\nmeasured rss 100 KiB/group\nmeasured time 4 ms/request\nanswered q = yes\nok\n";

    #[test]
    fn a_new_version_and_shared_processes_are_told_apart() {
        let now = format!("{ALONE_RUN}{SHARED_RUN}");
        let then = ALONE_RUN.replace("rss 400", "rss 800");
        let shown = "rss: 400 KiB/group, better (800)\ntime: 8 ms/request, as before (8)\nrss shared: 100 KiB/group, new, 0.25 of alone (400)\ntime shared: 4 ms/request, new, 0.50 of alone (8)\nanswers: 1 the same, 0 OTHERS, 1 new";
        assert_eq!(comparison(&then, &now).unwrap(), shown);
    }

    #[test]
    fn what_was_measured_in_another_way_is_not_compared() {
        let shown = |then: &str, now: &str, name: &str| {
            let all = comparison(then, now).unwrap();
            let line = all.lines().find(|line| line.starts_with(&format!("{name}: "))).unwrap();
            line.split_once(": ").unwrap().1.to_string()
        };
        let both = |shared: String| format!("{ALONE_RUN}{shared}");
        for (from, to, name, why) in [
            ("rss 100 KiB/group", "rss 100 KiB/process", "rss shared", "KiB/group there"),
            ("time 4 ms/request", "time 250 requests/s", "time shared", "ms/request there"),
            ("at_once=1", "at_once=4", "time shared", "at_once 4, not 1"),
            ("sessions=4", "sessions=1", "rss shared", "sessions 1, not 4"),
            ("span=start-to-answer", "span=answer", "time shared", "span answer, not start-to-answer"),
            ("q = yes", "q = no", "rss shared", "other answers"),
            ("answered q = yes\n", "", "rss shared", "no answers"),
        ] {
            let now = both(SHARED_RUN.replace(from, to));
            let line = shown(ALONE_RUN, &now, name);
            assert!(line.ends_with(&format!("new, not compared with alone: {why}")), "{line}");
        }
        let plain = both(SHARED_RUN.into()).replace("KiB/group", "KiB");
        assert!(shown("", &plain, "rss shared").ends_with("KiB of what? say KiB/process or KiB/group"));
        for (from, to, name, why) in [
            ("rss 400 KiB/group", "rss 100 KiB/process", "rss", "unit changed (400 KiB/group)"),
            ("time 8 ms/request", "time 125 requests/s", "time", "unit changed (8 ms/request)"),
            ("at_once=1", "at_once=4", "time", "not compared (8): at_once 4, not 1"),
            ("processes=4", "processes=1", "rss", "not compared (400): processes 1, not 4"),
            ("q = yes", "q = no", "rss", "not compared (400): other answers"),
            ("answered q = yes\n", "", "time", "not compared (8): other answers"),
        ] {
            let line = shown(ALONE_RUN, &ALONE_RUN.replace(from, to), name);
            assert!(line.ends_with(why), "{line}");
        }
        let elsewhere = "test other ... measured cost 5 ms\nanswered other = 1\nok\n";
        let now = format!("{}{elsewhere}", ALONE_RUN.replace("yes", "no"));
        assert_eq!(shown(&format!("{ALONE_RUN}{elsewhere}"), &now, "cost"), "5 ms, as before (5)");
    }

    #[test]
    fn repeats_give_the_least_and_have_to_agree() {
        let runs = |values: [u32; 2], answer: &str| {
            [
                format!("measured a {} ms\nanswered q = yes", values[0]),
                format!("measured a {} ms\nanswered q = {answer}", values[1]),
            ]
        };
        let shown = |then: [String; 2], now: [String; 2]| super::comparison(&then, &now).unwrap();
        assert_eq!(
            shown(runs([90, 10], "yes"), runs([11, 80], "yes")),
            "a: 11 ms, as before (10)\nanswers: 1 the same, 0 OTHERS, 0 new"
        );
        let unstable = shown(runs([90, 10], "yes"), runs([5, 80], "no"));
        assert_eq!(
            unstable,
            "a: 5 ms, not compared (10): other answers\nanswers: 1 the same, 0 OTHERS, 0 new\nanswers: OTHERS in a repeat of now"
        );
    }

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some((10.0, "ms")), None);
        assert_eq!((verdict(5.0).as_str(), verdict(13.0).as_str()), ("a: 5 ms, better (10)", "a: 13 ms, WORSE (10)"));
        assert!(verdict(12.0).contains("as before") && compare("a", 1.0, "ms", None, None).ends_with("new"));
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

    // Half are numbers, of which each 20th has another unit now, and half are answers of another test.
    fn compare_lines(lines: usize, percent: usize) {
        let half = lines / 2;
        let gone = half * percent / 100;
        let said = |from: usize, unit: &str| -> String {
            let metric = |n| format!("measured m{n} 2 {}\n", if n % 20 == 19 { unit } else { "ms" });
            let metrics: String = (from..half).map(metric).collect();
            let answers: String = (from..half).map(|n| format!("answered q{n} = {n}\n")).collect();
            format!("test numbers ... \n{metrics}ok\ntest answers ... \n{answers}ok\n")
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
