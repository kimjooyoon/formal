use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::subject::{self, Subject, Verdict, answers, apply, bench, commit, copy, counted, extract, flaky, run};
use crate::{Result, ship};

pub const ANSWER: &str = "answer.json";

// Each arm: its name, and what it may ask.
type Arms = [(&'static str, &'static [&'static str]); 2];

const PLAN_ARMS: Arms = [
    ("separate", &["find-ids", "ids", "show", "impact", "tests", "checks"]),
    ("checks-map", &["find-ids", "ids", "show", "checks-each", "checks-map"]),
];
const EDIT_ARMS: Arms =
    [("names", &["find", "show", "impact", "tests", "checks"]), ("ids", &["find-ids", "ids", "show-each", "bundle"])];

#[derive(Deserialize)]
struct Plans {
    commit: String,
    request: String,
    tasks: Vec<Plan>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Wanted {
    Plans,
    Commands,
    Choice,
    Unknown,
}

#[derive(Deserialize)]
struct Plan {
    name: String,
    ask: String,
    names: Vec<String>,
    wanted: Wanted,
    // The file to edit in between, and the line that is there afterwards.
    edit: Option<[String; 2]>,
}

#[derive(Deserialize)]
struct Edit {
    name: String,
    commit: String,
    // A later commit that put its tests right.
    tests: Option<String>,
    request: String,
    hidden: Vec<String>,
}

fn plans() -> Result<Plans> {
    Ok(serde_json::from_str(include_str!("tasks/plans.json"))?)
}

fn edits() -> Result<Vec<Edit>> {
    Ok(serde_json::from_str(include_str!("tasks/edits.json"))?)
}

fn named<'a, T>(all: &'a [T], name: &str, of: impl Fn(&T) -> &str) -> Result<&'a T> {
    let names = || all.iter().map(&of).collect::<Vec<_>>().join(" ");
    all.iter().find(|one| of(one) == name).ok_or_else(|| format!("no task {name}: {}", names()).into())
}

fn kinds(arms: &Arms, name: &str) -> Result<&'static [&'static str]> {
    Ok(named(arms, name, |(name, _)| name).map_err(|error| error.to_string().replace("task", "arm"))?.1)
}

fn brief(subject: &Subject, kinds: &[&str], request: &str) -> String {
    let kinds: Vec<String> = kinds
        .iter()
        .map(|kind| format!("{kind} {}", if kind.starts_with("find") { "WORDS" } else { "NAME.." }))
        .map(|kind| if kind == "impact NAME.." { "impact NAME".into() } else { kind })
        .map(|kind| format!("`{kind}`"))
        .collect();
    format!(
        "Work only in {}, keep files of your own only in {}, run what you build there only with XDG_CACHE_HOME={}, and read nothing of any other copy of {}. {}\n{}",
        subject.repo().display(),
        subject.file("own").display(),
        subject.file("cache").display(),
        ship::TOOL,
        request
            .replace("LOOK", &format!("`{}`", subject.look()))
            .replace("KINDS", &kinds.join(", "))
            .replace("ANSWER", &subject.file(ANSWER).display().to_string()),
        subject.judge()
    )
}

pub fn plan_arms() -> Result<String> {
    let plans = plans()?;
    let names: Vec<&str> = plans.tasks.iter().map(|task| &*task.name).collect();
    subject::arms("plan", PLAN_ARMS.map(|(name, _)| name), &names)
}

pub fn plan(task: &str, arm: &str, name: Option<&str>) -> Result<String> {
    let plans = plans()?;
    let (task, kinds) = (named(&plans.tasks, task, |task| &task.name)?, kinds(&PLAN_ARMS, arm)?);
    let subject = Subject::new(&format!("plan/{}/{arm}", task.name), name, kinds, |repo| {
        copy(&plans.commit, repo)?;
        commit(repo)
    })?;
    Ok(brief(&subject, kinds, &format!("{} {}", task.ask, plans.request)))
}

pub fn judge_plan(task: &str, subject: &Subject) -> Result<Verdict> {
    let plans = plans()?;
    let task = named(&plans.tasks, task, |task| &task.name)?;
    let text = fs::read_to_string(subject.file(ANSWER)).unwrap_or_default();
    let patch = subject.patch(&[])?;
    let wrong = wrong(task, &subject.repo(), &patch, &text)?;
    Ok(Verdict {
        is_solved: wrong.is_none(),
        said: wrong.unwrap_or_else(|| format!("{:?}", task.wanted).to_lowercase()),
        of: patch + &text,
    })
}

// Why an answer is wrong, if so.
fn wrong(task: &Plan, repo: &Path, patch: &str, text: &str) -> Result<Option<String>> {
    let Ok(got) = serde_json::from_str::<Value>(text) else { return Ok(Some("no answer".into())) };
    let changed: Vec<&str> = patch.lines().filter_map(|line| line.strip_prefix("+++ b/")).collect();
    match &task.edit {
        Some([file, line]) if changed != [file] || !patch.lines().any(|new| new.strip_prefix('+') == Some(line)) => {
            return Ok(Some(format!("no such edit of {file}")));
        }
        None if !changed.is_empty() => return Ok(Some(format!("changes {}", changed.join(" ")))),
        _ => {}
    }
    Ok(compared(&truth(task, repo)?, &got))
}

fn truth(task: &Plan, repo: &Path) -> Result<Value> {
    let ask = |kind: &str| -> Result<Vec<Value>> {
        answers(repo, &task.names.iter().map(|name| format!("{kind} {name}")).collect::<Vec<_>>())
    };
    let ids: Vec<Vec<Value>> = ask("ids")?
        .iter()
        .map(|said| said["answer"].as_str().unwrap_or_default().lines().map(Value::from).collect())
        .collect();
    let is_fitting = |ids: &Vec<Value>| match task.wanted {
        Wanted::Unknown => ids.is_empty(),
        Wanted::Choice => ids.len() > 1,
        _ => ids.len() == 1,
    };
    if !ids.iter().all(is_fitting) {
        return Err(format!("{}: the names don't fit the task any more", task.name).into());
    }
    Ok(match task.wanted {
        Wanted::Unknown => json!({"unknown": task.names}),
        Wanted::Choice => json!({"choice": ids.concat()}),
        Wanted::Plans | Wanted::Commands => {
            let (tests, checks) = (ask("tests")?, ask("checks")?);
            let plan = |at: usize| {
                let of = |all: &Value, part: &str| -> Vec<Value> {
                    all.as_array().into_iter().flatten().map(|one| one[part].clone()).collect()
                };
                let mut plan = json!({"id": ids[at][0], "checks": of(&checks[at]["answer"]["checks"], "argv")});
                if task.wanted == Wanted::Plans {
                    plan["tests"] = of(&tests[at]["answer"]["linked"], "name").into();
                }
                plan
            };
            json!({"plans": (0..ids.len()).map(plan).collect::<Vec<_>>()})
        }
    })
}

fn set(of: &Value) -> BTreeSet<String> {
    let one = |one: &Value| one.get("argv").unwrap_or(one).to_string();
    of.as_array().into_iter().flatten().map(one).collect()
}

fn compared(wanted: &Value, got: &Value) -> Option<String> {
    let count = |of: &Value| of.as_array().map_or(0, Vec::len);
    if let Some(plans) = wanted["plans"].as_array() {
        if count(&got["plans"]) != plans.len() {
            return Some(format!("{} of {} plans", count(&got["plans"]), plans.len()));
        }
        for (at, plan) in plans.iter().enumerate() {
            let got = &got["plans"][at];
            if got["id"] != plan["id"] {
                return Some(format!("another definition than {}", plan["id"]));
            }
            let parts = plan.as_object().into_iter().flatten().filter(|(part, _)| *part != "id");
            if let Some((part, _)) = parts.into_iter().find(|(part, wanted)| set(&got[part.as_str()]) != set(wanted)) {
                return Some(format!("other {part} of {}", plan["id"]));
            }
        }
        return None;
    }
    let part = if wanted.get("choice").is_some() { "choice" } else { "unknown" };
    match got.get("plans") {
        Some(_) if part == "choice" => Some(format!("chose where {} fit", count(&wanted[part]))),
        Some(_) => Some("went on after an error".into()),
        None if set(&got[part]) != set(&wanted[part]) => Some(format!("other {part}")),
        None => None,
    }
}

pub fn edit_arms() -> Result<String> {
    let edits = edits()?;
    let names: Vec<&str> = edits.iter().map(|task| &*task.name).collect();
    subject::arms("edit", EDIT_ARMS.map(|(name, _)| name), &names)
}

const EDIT: &str = "Read code by LOOK, run in the folder where you work: requests from stdin, one per line, one JSON answer or error each: KINDS. Open files only to edit them. Leave tests/ as it is: other tests will judge, and all of these too that ask for nothing else than this.";

pub fn edit(task: &str, arm: &str, name: Option<&str>) -> Result<String> {
    let edits = edits()?;
    let (task, kinds) = (named(&edits, task, |task| &task.name)?, kinds(&EDIT_ARMS, arm)?);
    let subject = Subject::new(&format!("edit/{}/{arm}", task.name), name, kinds, |repo| before(task, repo))?;
    Ok(brief(&subject, kinds, &format!("{} {EDIT}", task.request)))
}

fn before(task: &Edit, repo: &Path) -> Result<()> {
    copy(&format!("{}^", task.commit), repo)?;
    commit(repo)
}

const CODE: [&str; 2] = [".", ":!tests"];

pub fn judge_edit(task: &str, subject: &Subject) -> Result<Verdict> {
    let edits = edits()?;
    let task = named(&edits, task, |task| &task.name)?;
    edited(task, subject.patch(&CODE)?, &bench(&task.commit)?)
}

// The code of a subject with the tests that came with the real change.
fn edited(task: &Edit, patch: String, place: &Path) -> Result<Verdict> {
    before(task, place)?;
    if let Some(why) = apply(place, &patch)? {
        return Ok(Verdict { is_solved: false, said: why, of: patch });
    }
    fs::remove_dir_all(place.join("tests"))?;
    extract(task.tests.as_ref().unwrap_or(&task.commit), &["tests"], place)?;
    let Some(ran) = run(place, &["test", "--no-fail-fast"], &[])? else {
        return Ok(Verdict { is_solved: false, said: "doesn't compile".into(), of: patch });
    };
    let hidden = |name: &String| task.hidden.contains(name);
    let missing = task.hidden.iter().filter(|name| !ran.tests.contains_key(*name)).count();
    let said = format!(
        "hidden {}, others {}{}{}",
        counted(ran.tests.iter().filter(|(name, _)| hidden(name))),
        counted(ran.tests.iter().filter(|(name, _)| !hidden(name))),
        if missing == 0 { String::new() } else { format!(", {missing} hidden didn't run") },
        flaky(&ran.flaky)
    );
    Ok(Verdict { is_solved: missing == 0 && ran.tests.values().all(|passed| *passed), said, of: patch })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subject::diff;

    // The change as it was really made.
    fn real(task: &Edit) -> Result<String> {
        let range = [&*format!("{}^", task.commit), &*task.commit, "--"];
        diff(Path::new("."), &[&range[..], &CODE].concat())
    }

    #[test]
    fn only_the_right_answer_is_solved() {
        let argv = json!(["cargo", "test"]);
        let plans = json!({"plans": [{"id": "a", "tests": ["x", "y"], "checks": [argv]}]});
        let same = json!({"plans": [{"id": "a", "tests": ["y", "x", "x"], "checks": [{"repo": "r", "argv": argv}]}]});
        assert_eq!(compared(&plans, &same), None);
        for (part, to, why) in [
            ("id", json!("b"), "another definition than \"a\""),
            ("tests", json!(["x"]), "other tests of \"a\""),
            ("checks", json!([]), "other checks of \"a\""),
        ] {
            let mut other = plans.clone();
            other["plans"][0][part] = to;
            assert_eq!(compared(&plans, &other).unwrap(), why);
        }
        assert_eq!(compared(&plans, &json!({"unknown": ["a"]})).unwrap(), "0 of 1 plans");
        let commands = json!({"plans": [{"id": "a", "checks": [argv]}]});
        assert_eq!(compared(&commands, &same), None);
        let (choice, unknown) = (json!({"choice": ["a", "b"]}), json!({"unknown": ["c"]}));
        assert_eq!(compared(&choice, &json!({"choice": ["b", "a"]})), None);
        assert_eq!(compared(&unknown, &unknown), None);
        assert_eq!(compared(&choice, &plans).unwrap(), "chose where 2 fit");
        assert_eq!(compared(&choice, &json!({"choice": ["a"]})).unwrap(), "other choice");
        assert_eq!(compared(&unknown, &plans).unwrap(), "went on after an error");
    }

    #[test]
    fn every_task_and_arm_has_its_place() {
        let (plans, edits) = (plans().unwrap(), edits().unwrap());
        for wanted in [Wanted::Plans, Wanted::Commands, Wanted::Choice, Wanted::Unknown] {
            assert!(plans.tasks.iter().any(|task| task.wanted == wanted), "{wanted:?}");
        }
        assert!(plans.tasks.iter().any(|task| task.edit.is_some()), "an ID that gets old");
        assert!(edits.iter().all(|task| !task.hidden.is_empty()));
        assert!(kinds(&PLAN_ARMS, "separate").unwrap().iter().all(|kind| *kind != "checks-map"));
        assert!(kinds(&EDIT_ARMS, "neither").unwrap_err().to_string().starts_with("no arm neither: names ids"));
    }

    // What the original says of each task without a change, and with the one that was really made.
    #[test]
    #[ignore = "a measurement"]
    fn edit_tasks() {
        if std::env::var_os("FORMAL_LONG").is_none() {
            return;
        }
        for task in edits().unwrap() {
            let place = Path::new("target/bench").join(&task.commit).join(ship::TOOL);
            for (name, patch, is_right) in [("unchanged", String::new(), false), ("real", real(&task).unwrap(), true)] {
                let Verdict { is_solved, said, .. } = edited(&task, patch, &place).unwrap();
                println!("answered edit.{}.{name} = {said}", task.name);
                assert_eq!(is_solved, is_right, "{}: {said}", task.name);
                assert!(said.starts_with("hidden "), "{}: {said}", task.name);
            }
        }
    }
}
