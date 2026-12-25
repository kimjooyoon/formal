use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::fault::fault;
use crate::subject::{self, Subject, Verdict, answers, apply, bench, commit, copy, counted, extract, run, tell_flaky};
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
    let names = || all.iter().map(&of).collect::<Vec<_>>();
    all.iter().find(|one| of(one) == name).ok_or_else(|| fault!("no_such", "name": name, "names": names()))
}

fn kinds(arms: &Arms, name: &str) -> Result<&'static [&'static str]> {
    Ok(named(arms, name, |(name, _)| name)?.1)
}

fn brief(subject: &Subject, kinds: &[&str], request: &str) -> Value {
    let kinds: Vec<String> = kinds
        .iter()
        .map(|kind| format!("{kind} {}", if kind.starts_with("find") { "WORDS" } else { "NAME.." }))
        .map(|kind| if kind == "impact NAME.." { "impact NAME".into() } else { kind })
        .map(|kind| format!("`{kind}`"))
        .collect();
    subject.brief(format!(
        "Work only in {}, keep files of your own only in {}, run what you build there only with XDG_CACHE_HOME={}, and read nothing of any other copy of {}. {}",
        subject.repo().display(),
        subject.file("own").display(),
        subject.file("cache").display(),
        ship::TOOL,
        request
            .replace("LOOK", &format!("`{}`", subject.look()))
            .replace("KINDS", &kinds.join(", "))
            .replace("ANSWER", &subject.file(ANSWER).display().to_string())
    ))
}

pub fn plan_arms() -> Result<Value> {
    let plans = plans()?;
    let names: Vec<&str> = plans.tasks.iter().map(|task| &*task.name).collect();
    subject::arms("plan", PLAN_ARMS.map(|(name, _)| name), &names)
}

pub fn plan(task: &str, arm: &str, name: Option<&str>) -> Result<Value> {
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
        said: wrong.unwrap_or_else(|| json!({"right":format!("{:?}", task.wanted).to_lowercase()})),
        of: patch + &text,
    })
}

// Why an answer is wrong, if so.
fn wrong(task: &Plan, repo: &Path, patch: &str, text: &str) -> Result<Option<Value>> {
    let Ok(got) = serde_json::from_str::<Value>(text) else { return Ok(Some(json!({"wrong":"no_answer"}))) };
    if let Some(why) = misedited(task.edit.as_ref(), patch) {
        return Ok(Some(why));
    }
    Ok(compared(&truth(task, repo)?, &got))
}

// A subject changes what its task says, and nothing where it says nothing.
fn misedited(edit: Option<&[String; 2]>, patch: &str) -> Option<Value> {
    let changed: Vec<&str> = patch.lines().filter_map(|line| line.strip_prefix("+++ b/")).collect();
    match edit {
        Some([file, line]) if changed != [file] || !patch.lines().any(|new| new.strip_prefix('+') == Some(line)) => {
            Some(json!({"wrong":"no_such_edit","file":file}))
        }
        None if !changed.is_empty() => Some(json!({"wrong":"changes","files":changed})),
        _ => None,
    }
}

fn truth(task: &Plan, repo: &Path) -> Result<Value> {
    let ask = |kind: &str| -> Result<Vec<Value>> {
        answers(repo, &task.names.iter().map(|name| format!("{kind} {name}")).collect::<Vec<_>>())
    };
    let ids: Vec<Vec<Value>> =
        ask("ids")?.iter().map(|said| said["answer"].as_array().cloned().unwrap_or_default()).collect();
    let is_fitting = |ids: &Vec<Value>| match task.wanted {
        Wanted::Unknown => ids.is_empty(),
        Wanted::Choice => ids.len() > 1,
        _ => ids.len() == 1,
    };
    if !ids.iter().all(is_fitting) {
        return Err(fault!("names_dont_fit", "task": task.name));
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

fn compared(wanted: &Value, got: &Value) -> Option<Value> {
    let count = |of: &Value| of.as_array().map_or(0, Vec::len);
    if let Some(plans) = wanted["plans"].as_array() {
        if count(&got["plans"]) != plans.len() {
            return Some(json!({"wrong":"plans","got":count(&got["plans"]),"wanted":plans.len()}));
        }
        for (at, plan) in plans.iter().enumerate() {
            let got = &got["plans"][at];
            if got["id"] != plan["id"] {
                return Some(json!({"wrong":"id","of":plan["id"]}));
            }
            let parts = plan.as_object().into_iter().flatten().filter(|(part, _)| *part != "id");
            if let Some((part, _)) = parts.into_iter().find(|(part, wanted)| set(&got[part.as_str()]) != set(wanted)) {
                return Some(json!({"wrong":part,"of":plan["id"]}));
            }
        }
        return None;
    }
    let part = if wanted.get("choice").is_some() { "choice" } else { "unknown" };
    match got.get("plans") {
        Some(_) if part == "choice" => Some(json!({"wrong":"chose","fit":count(&wanted[part])})),
        Some(_) => Some(json!({"wrong":"went_on"})),
        None if set(&got[part]) != set(&wanted[part]) => Some(json!({"wrong":part})),
        None => None,
    }
}

pub fn edit_arms() -> Result<Value> {
    let edits = edits()?;
    let names: Vec<&str> = edits.iter().map(|task| &*task.name).collect();
    subject::arms("edit", EDIT_ARMS.map(|(name, _)| name), &names)
}

const EDIT: &str = "Read code by LOOK, run in the folder where you work: requests from stdin, one per line, one JSON answer or error each: KINDS. Open files only to edit them. Leave tests/ as it is: other tests will judge, and all of these too that ask for nothing else than this.";

pub fn edit(task: &str, arm: &str, name: Option<&str>) -> Result<Value> {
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
        return Ok(Verdict::rejected(why, patch));
    }
    fs::remove_dir_all(place.join("tests"))?;
    extract(task.tests.as_ref().unwrap_or(&task.commit), &["tests"], place)?;
    let Some(ran) = run(place, &["test", "--no-fail-fast"], &[])? else {
        return Ok(Verdict::rejected(json!({"rejected":"not_compiled"}), patch));
    };
    let hidden = |name: &String| task.hidden.contains(name);
    let missing = task.hidden.iter().filter(|name| !ran.tests.contains_key(*name)).count();
    let mut said = json!({
        "hidden": counted(ran.tests.iter().filter(|(name, _)| hidden(name))),
        "others": counted(ran.tests.iter().filter(|(name, _)| !hidden(name))),
        "hidden_not_run": missing,
    });
    tell_flaky(&mut said, ran.flaky);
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
        for (part, to, why) in
            [("id", json!("b"), "id"), ("tests", json!(["x"]), "tests"), ("checks", json!([]), "checks")]
        {
            let mut other = plans.clone();
            other["plans"][0][part] = to;
            assert_eq!(compared(&plans, &other).unwrap(), json!({"wrong":why,"of":"a"}));
        }
        let none = compared(&plans, &json!({"unknown": ["a"]})).unwrap();
        assert_eq!(none, json!({"wrong":"plans","got":0,"wanted":1}));
        let commands = json!({"plans": [{"id": "a", "checks": [argv]}]});
        assert_eq!(compared(&commands, &same), None);
        let (choice, unknown) = (json!({"choice": ["a", "b"]}), json!({"unknown": ["c"]}));
        assert_eq!(compared(&choice, &json!({"choice": ["b", "a"]})), None);
        assert_eq!(compared(&unknown, &unknown), None);
        assert_eq!(compared(&choice, &plans).unwrap(), json!({"wrong":"chose","fit":2}));
        assert_eq!(compared(&choice, &json!({"choice": ["a"]})).unwrap(), json!({"wrong":"choice"}));
        assert_eq!(compared(&unknown, &plans).unwrap(), json!({"wrong":"went_on"}));
    }

    #[test]
    fn a_subject_changes_what_its_task_says() {
        let edit = ["a.rs".to_string(), "x".to_string()];
        let why = |edit, patch| misedited(edit, patch).map(|why| why["wrong"].clone());
        let made = "+++ b/a.rs\n+x\n";
        assert_eq!((why(None, ""), why(Some(&edit), made)), (None, None));
        assert_eq!(why(None, made), Some("changes".into()));
        for other in ["", "+++ b/b.rs\n+x\n", "+++ b/a.rs\n+y\n"] {
            assert_eq!(why(Some(&edit), other), Some("no_such_edit".into()), "{other}");
        }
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
        let wanted = fault!("no_such", "name": "neither", "names": ["names", "ids"]);
        assert_eq!(kinds(&EDIT_ARMS, "neither").unwrap_err(), wanted);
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
                assert!(said["hidden"].is_object(), "{}: {said}", task.name);
            }
        }
    }
}
