use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::fault::{At, fault};
use crate::{Result, digest, git, near, ship, write};

pub const MARK: &str = "#[ignore = \"a measurement\"]";
const NOISE: f32 = 0.25;

const SHOWN: usize = 3;
const LONG: usize = 200;
const AROUND: usize = 50;

const RAW: &str = "target/measures.jsonl";
const KEPT: usize = 100;
const ALONE: &str = "alone";
const OTHER_ANSWERS: &str = "other_answers";

pub fn measure(name: &str, commit: &str) -> Result<Value> {
    let _held = ship::wait_for(Path::new("target/.cargo-measure-lock"), "measure")?;
    let old = Path::new("target/measured");
    fs::create_dir_all(old)?;
    let git = |args: &[&str]| git(Path::new("."), args);
    if old.canonicalize()? != Path::new(".").canonicalize()?.join(old) {
        return Err(fault!("measure_checkout"));
    }
    if fs::read_dir(old)?.next().is_none() {
        git(&["clone", "-q", "--shared", "--no-checkout", ".", "target/measured"])?;
    }
    if !old.join(".git").is_dir() {
        return Err(fault!("measure_checkout"));
    }
    let commit = git(&["rev-parse", commit])?;
    git(&["-C", "target/measured", "checkout", "-q", "--force", &commit])?;
    let args = [
        "test",
        "--release",
        "--message-format=json-render-diagnostics",
        name,
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ];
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
        let (text, artifacts) = near::said((at == 0).then_some(old), &args, said[at].is_empty())?;
        let mut run = [&before, &now][at].clone();
        run["start"] = json!(start);
        run["artifacts"] = artifacts;
        run["said"] = Said(&text).raw();
        runs.push(run);
        said[at].push(text);
    }
    let kept = fs::read_to_string(RAW).unwrap_or_default();
    let new = json!({"args":args,"runs":runs}).to_string();
    let lines: Vec<&str> = kept.lines().chain([new.as_str()]).collect();
    write(Path::new(RAW), lines[lines.len().saturating_sub(KEPT)..].join("\n") + "\n")?;
    let [then, now] = &said;
    comparison(then, now).at("name", name).at("raw", RAW)
}

// How many there are no more, and the first of them.
fn missing<'a>(remaining: impl Iterator<Item = (&'a str, usize)>) -> Option<Value> {
    let (mut total, mut first) = (0, BTreeMap::new());
    for (name, n) in remaining.filter(|(_, n)| *n != 0) {
        total += n;
        if first.len() < SHOWN {
            first.insert(name, n);
        }
    }
    (total > 0).then(|| json!({"count":total,"first":first}))
}

// As short as it is written: 0.1, not what an f64 makes of it.
fn short(value: f32) -> Value {
    value.to_string().parse::<f64>().map_or(Value::Null, |value| json!(value))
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
    fn sharing(self, shared: &Number, least: impl Fn(&Number) -> f32, is_unsure: bool) -> Option<Value> {
        let alone = self.alone(shared)?;
        let is_free = |key: &str| ["mode", "processes"].contains(&key);
        let answers = self.answered(shared);
        let why = if shared.unit != alone.unit {
            json!({"unit":alone.unit})
        } else if !shared.unit.contains('/') {
            // Of what? It has to be KiB/process or KiB/group.
            json!("unit_without_per")
        } else if let Some(other) = other(&alone.under, &shared.under, is_free) {
            other
        } else if answers.is_empty() {
            json!("no_answers")
        } else if is_unsure || answers != self.answered(&alone) {
            json!(OTHER_ANSWERS)
        } else if least(&alone) <= 0.0 {
            json!("nothing_there")
        } else {
            let ratio = (least(shared) / least(&alone) * 100.0).round() / 100.0;
            return Some(json!({"value":short(least(&alone)),"ratio":short(ratio)}));
        };
        Some(json!({"is":"not_compared","why":why}))
    }
}

// The first condition that was another one: what it was and what it is.
fn other(then: &Under, now: &Under, is_free: impl Fn(&str) -> bool) -> Option<Value> {
    let keys: BTreeSet<&str> = then.keys().chain(now.keys()).copied().filter(|key| !is_free(key)).collect();
    let key = keys.into_iter().find(|key| then.get(key) != now.get(key))?;
    Some(json!({key:[then.get(key), now.get(key)]}))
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

fn comparison(then: &[String], now: &[String]) -> Result<Value> {
    #[derive(Default)]
    struct Entry<'a> {
        baseline: Option<Number<'a>>,
        old: usize,
        new: usize,
        index: usize,
    }
    let [olds, news] = [then, now].map(|runs| runs.iter().map(|text| Said(text)).collect::<Vec<_>>());
    let [then, now] = [&olds, &news].map(|runs| runs.first().copied().unwrap_or(Said("")));
    let (mut answers, mut doubtful) = answers(then, now);
    let (mut unstable, mut unsure) = (Vec::new(), BTreeSet::new());
    for (which, runs) in [("before", &olds), ("now", &news)] {
        for run in runs.iter().skip(1) {
            let (_, tests) = self::answers(runs[0], *run);
            if !tests.is_empty() {
                unstable.push(which);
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
    let mut rows = Vec::new();
    for number in now.numbers() {
        let entry = metrics.entry(number.name.clone()).or_default();
        entry.new += 1;
        if entry.new == 1 {
            entry.index = rows.len();
            let before = entry.baseline.as_ref().map(|before| (least_then(before), before.unit));
            let other = entry.baseline.as_ref().and_then(|before| {
                let is_doubtful = doubtful.contains(number.test) || doubtful.contains(before.test);
                other(&before.under, &number.under, |_| false).or(is_doubtful.then(|| OTHER_ANSWERS.into()))
            });
            let mut row = compare(&number.name, least_now(&number), number.unit, before, other);
            if let Some(sharing) = now.sharing(&number, &least_now, unsure.contains(number.test)) {
                row[ALONE] = sharing;
            }
            rows.push(row);
        }
    }
    for (name, e) in &metrics {
        if e.old > 1 || e.new > 1 {
            let warning = json!({"name":name,"is":"duplicate","count":[e.old, e.new]});
            if e.new == 0 {
                rows.push(warning);
            } else {
                rows[e.index] = warning;
            }
        }
    }
    let mut said = json!({"metrics":rows});
    if let Some(gone) = missing(metrics.iter().map(|(name, e)| (&**name, e.old.saturating_sub(e.new)))) {
        said["missing"] = gone;
    }
    if !unstable.is_empty() {
        // A repeat of the same version answered otherwise.
        answers["unstable"] = json!(unstable);
    }
    if !answers.is_null() {
        said["answers"] = answers;
    }
    if said == json!({"metrics":[]}) { Err(fault!("nothing_measured")) } else { Ok(said) }
}

fn number(line: &str) -> Option<(&str, f32, &str)> {
    metric(line)
}

pub(crate) fn metric<T: std::str::FromStr>(line: &str) -> Option<(&str, T, &str)> {
    let mut words = line.split_once("measured ")?.1.split(' ');
    Some((words.next()?, words.next()?.parse().ok()?, words.next()?))
}

// Null if nothing is answered.
fn answers<'a>(then: Said<'a>, now: Said<'a>) -> (Value, BTreeSet<&'a str>) {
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
    let absent = missing(before.iter().map(|(q, values)| (&**q, values.len())));
    if same + new + others.len() == 0 && absent.is_none() {
        return (Value::Null, tests);
    }
    let show = |(question, then, now): &(Cow<str>, &str, &str)| {
        let start = then.chars().zip(now.chars()).take_while(|(then, now)| then == now).count().saturating_sub(AROUND);
        let part = |answer: &str| answer.chars().skip(start).take(LONG).collect::<String>();
        json!({"question":question,"from":start,"then":part(then),"now":part(now)})
    };
    let mut said = json!({"same":same,"others":others.len(),"new":new});
    if !others.is_empty() {
        said["first"] = others.iter().take(SHOWN).map(show).collect();
    }
    if others.len() > SHOWN {
        said["more"] = others.iter().skip(SHOWN).map(|(question, ..)| question.as_ref()).collect();
    }
    if let Some(absent) = absent {
        said["missing"] = absent;
    }
    (said, tests)
}

fn compare(name: &str, value: f32, unit: &str, before: Option<(f32, &str)>, other: Option<Value>) -> Value {
    let mut said = json!({"name":name,"value":short(value),"unit":unit,"is":"new"});
    let Some((before, previous_unit)) = before else { return said };
    said["before"] = short(before);
    said["is"] = if unit != previous_unit {
        said["before_unit"] = previous_unit.into();
        "unit_changed"
    } else if let Some(other) = other {
        said["why"] = other;
        "not_compared"
    } else {
        match value - before {
            change if change.abs() <= before.abs() * NOISE => "same",
            change if change < 0.0 => "better",
            _ => "worse",
        }
    }
    .into();
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comparison(then: &str, now: &str) -> Result<Value> {
        super::comparison(&[then.into()], &[now.into()])
    }

    fn answers(then: &str, now: &str) -> Value {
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
        let first = json!([{"question":"audit","from":250,"then":format!("{end}5"),"now":format!("{end}6")}]);
        let gone = json!({"count":1,"first":{"gone":1}});
        assert_eq!(answers(&then, &now), json!({"same":2,"others":1,"new":2,"first":first,"missing":gone}));
        let gone = json!({"count":4,"first":{"audit":1,"gone":1,"next":2}});
        assert_eq!(answers(&then, "measured a 5 ms"), json!({"same":0,"others":0,"new":0,"missing":gone}));
        let many = |answer| (0..SHOWN + 2).map(|n| format!("answered q{n} = {answer}\n")).collect::<String>();
        let said = answers(&many(1), &many(2));
        assert_eq!((said["first"].as_array().unwrap().len(), &said["more"]), (SHOWN, &json!(["q3", "q4"])));
    }

    // Name, value and verdict of each metric.
    fn rows(said: &Value) -> Vec<String> {
        let row = |row: &Value| {
            let text = |name: &str| row[name].as_str().map_or(row[name].to_string(), str::to_string);
            ["name", "value", "is", "before"].map(text).join(" ")
        };
        said["metrics"].as_array().unwrap().iter().map(row).collect()
    }

    #[test]
    fn missing_and_ambiguous_measurements_have_no_verdict() {
        let then = "measured time 2 ms\nmeasured rss 40 bytes\nanswered q = yes\nanswered q = yes";
        let now = "measured time 1500 us\nanswered q = yes";
        let time =
            json!({"name":"time","value":1500.0,"unit":"us","is":"unit_changed","before":2.0,"before_unit":"ms"});
        let gone = |name: &str, n: usize| json!({"count":n,"first":{name:n}});
        let wanted = json!({"metrics":[time],"missing":gone("rss", 1),
            "answers":{"same":1,"others":0,"new":0,"missing":gone("q", 1)}});
        assert_eq!(comparison(then, now).unwrap(), wanted);
        let nothing = comparison(then, "").unwrap();
        assert_eq!(nothing["missing"], json!({"count":2,"first":{"rss":1,"time":1}}));
        assert_eq!((&nothing["metrics"], &nothing["answers"]["missing"]), (&json!([]), &gone("q", 2)));
        let new = comparison("", now).unwrap();
        assert_eq!((rows(&new), &new["answers"]["new"]), (vec!["time 1500.0 new null".into()], &json!(1)));
        let duplicate = "measured time 2 ms\nmeasured time 3 ms";
        let twice = |old: usize, new: usize| json!([{"name":"time","is":"duplicate","count":[old, new]}]);
        assert_eq!(
            comparison(duplicate, "measured time 3 ms").unwrap(),
            json!({"metrics":twice(2, 1),"missing":gone("time", 1)})
        );
        assert_eq!(comparison(duplicate, "").unwrap(), json!({"metrics":twice(2, 0),"missing":gone("time", 2)}));
        assert_eq!(comparison("", duplicate).unwrap(), json!({"metrics":twice(0, 2)}));
        let beside = format!("measured a 1 ms\n{duplicate}");
        let said = comparison(&beside, &beside).unwrap();
        let first = &said["metrics"][0]["name"];
        assert_eq!((first, &said["metrics"][1]), (&json!("a"), &twice(2, 2)[0]), "in the place of its own row");
        let swapped = comparison("measured a 4 ms\nmeasured b 4 ms", "measured b 3 ms\nmeasured a 5 ms").unwrap();
        assert_eq!(rows(&swapped), ["b 3.0 same 4.0", "a 5.0 same 4.0"]);
        assert!(comparison("", "").unwrap_err().is("nothing_measured"));
    }

    const ALONE_RUN: &str = "test rss ... under mode=alone processes=4 sessions=4 at_once=1 span=start-to-answer\nmeasured rss 400 KiB/group\nmeasured time 8 ms/request\nanswered q = yes\n";
    const SHARED_RUN: &str = "under mode=shared processes=1 sessions=4 at_once=1 span=start-to-answer\nmeasured rss 100 KiB/group\nmeasured time 4 ms/request\nanswered q = yes\nok\n";

    #[test]
    fn a_new_version_and_shared_processes_are_told_apart() {
        let now = format!("{ALONE_RUN}{SHARED_RUN}");
        let then = ALONE_RUN.replace("rss 400", "rss 800");
        let said = comparison(&then, &now).unwrap();
        let wanted =
            ["rss 400.0 better 800.0", "time 8.0 same 8.0", "rss shared 100.0 new null", "time shared 4.0 new null"];
        assert_eq!(rows(&said), wanted);
        assert_eq!(said["metrics"][2]["alone"], json!({"value":400.0,"ratio":0.25}));
        assert_eq!(said["metrics"][3]["alone"], json!({"value":8.0,"ratio":0.5}));
        assert_eq!(said["answers"], json!({"same":1,"others":0,"new":1}));
    }

    #[test]
    fn what_was_measured_in_another_way_is_not_compared() {
        let shown = |then: &str, now: &str, name: &str| {
            let all = comparison(then, now).unwrap();
            all["metrics"].as_array().unwrap().iter().find(|row| row["name"] == name).unwrap().clone()
        };
        let both = |shared: String| format!("{ALONE_RUN}{shared}");
        for (from, to, name, why) in [
            ("rss 100 KiB/group", "rss 100 KiB/process", "rss shared", json!({"unit":"KiB/group"})),
            ("time 4 ms/request", "time 250 requests/s", "time shared", json!({"unit":"ms/request"})),
            ("at_once=1", "at_once=4", "time shared", json!({"at_once":["1", "4"]})),
            ("sessions=4", "sessions=1", "rss shared", json!({"sessions":["4", "1"]})),
            ("span=start-to-answer", "span=answer", "time shared", json!({"span":["start-to-answer", "answer"]})),
            ("q = yes", "q = no", "rss shared", json!(OTHER_ANSWERS)),
            ("answered q = yes\n", "", "rss shared", json!("no_answers")),
        ] {
            let row = shown(ALONE_RUN, &both(SHARED_RUN.replace(from, to)), name);
            assert_eq!((&row["is"], &row["alone"]), (&json!("new"), &json!({"is":"not_compared","why":why})));
        }
        let plain = both(SHARED_RUN.into()).replace("KiB/group", "KiB");
        assert_eq!(shown("", &plain, "rss shared")["alone"]["why"], "unit_without_per");
        for (from, to, name, before, why) in [
            ("at_once=1", "at_once=4", "time", 8.0, json!({"at_once":["1", "4"]})),
            ("processes=4", "processes=1", "rss", 400.0, json!({"processes":["4", "1"]})),
            ("q = yes", "q = no", "rss", 400.0, json!(OTHER_ANSWERS)),
            ("answered q = yes\n", "", "time", 8.0, json!(OTHER_ANSWERS)),
        ] {
            let row = shown(ALONE_RUN, &ALONE_RUN.replace(from, to), name);
            assert_eq!((&row["is"], &row["before"], &row["why"]), (&json!("not_compared"), &json!(before), &why));
        }
        for (from, to, name, unit) in [
            ("rss 400 KiB/group", "rss 100 KiB/process", "rss", "KiB/group"),
            ("time 8 ms/request", "time 125 requests/s", "time", "ms/request"),
        ] {
            let row = shown(ALONE_RUN, &ALONE_RUN.replace(from, to), name);
            assert_eq!((&row["is"], &row["before_unit"]), (&json!("unit_changed"), &json!(unit)));
        }
        let elsewhere = "test other ... measured cost 5 ms\nanswered other = 1\nok\n";
        let now = format!("{}{elsewhere}", ALONE_RUN.replace("yes", "no"));
        assert_eq!(shown(&format!("{ALONE_RUN}{elsewhere}"), &now, "cost")["is"], "same");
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
        let same = shown(runs([90, 10], "yes"), runs([11, 80], "yes"));
        assert_eq!(rows(&same), ["a 11.0 same 10.0"]);
        assert_eq!(same["answers"], json!({"same":1,"others":0,"new":0}));
        let unstable = shown(runs([90, 10], "yes"), runs([5, 80], "no"));
        assert_eq!(rows(&unstable), ["a 5.0 not_compared 10.0"]);
        assert_eq!(unstable["answers"], json!({"same":1,"others":0,"new":0,"unstable":["now"]}));
    }

    #[test]
    fn numbers_are_found_and_compared() {
        assert_eq!(number("test tests::speed ... measured next.ms 5.5 ms"), Some(("next.ms", 5.5, "ms")));
        assert_eq!((number("measured next.ms fast ms"), number("test tests::speed ... ok")), (None, None));
        let verdict = |value| compare("a", value, "ms", Some((10.0, "ms")), None)["is"].clone();
        assert_eq!([verdict(5.0), verdict(13.0), verdict(12.0)], ["better", "worse", "same"]);
        assert_eq!(compare("a", 0.1, "ms", None, None), json!({"name":"a","value":0.1,"unit":"ms","is":"new"}));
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
        let mut shown = Value::Null;
        for _ in 0..ROUNDS {
            let start = std::time::Instant::now();
            shown = comparison(&then, &now).unwrap();
            times.push(start.elapsed().as_micros());
        }
        times.sort_unstable();
        let count = |is: &str| shown["metrics"].as_array().unwrap().iter().filter(|row| row["is"] == is).count();
        let changed = (gone..half).filter(|n| n % 20 == 19).count();
        let missing = |of: &Value| usize::from(gone == 0 || of["missing"]["count"] == gone);
        let is_wrong = [count("unit_changed") != changed, count("same") != half - gone - changed];
        let wrong = is_wrong.iter().filter(|wrong| **wrong).count() + 2 - missing(&shown) - missing(&shown["answers"]);
        let name = format!("compare.{lines}.{percent}");
        println!("measured {name}.median {} us", (times[ROUNDS / 2 - 1] + times[ROUNDS / 2]) / 2);
        println!("measured {name}.peak {} KiB/process", peak());
        println!("measured {name}.said {} bytes", shown.to_string().len());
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
