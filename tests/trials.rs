use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const ARMS: [&str; 2] = ["separate", "checks-map"];

fn formal(cache: &Path, args: &[&str]) -> String {
    let mut call = Command::new(env!("CARGO_BIN_EXE_formal"));
    let done = call.args(args).env("XDG_CACHE_HOME", cache).env_remove("FORMAL_ROOT").output().unwrap();
    String::from_utf8(done.stdout).unwrap().trim().into()
}

// A cache of its own with runs as they are after their first try, without the copies that agents work in.
struct Runs(PathBuf);

impl Drop for Runs {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

impl Runs {
    fn new(name: &str) -> Runs {
        let cache = std::env::temp_dir().join(format!("formal trials {name} {}", std::process::id()));
        _ = fs::remove_dir_all(&cache);
        Runs(cache)
    }

    fn folder(&self, run: &str) -> PathBuf {
        self.0.join("formal/trials").join(run)
    }

    fn put(&self, run: &str, solved: bool, calls: usize) {
        let folder = self.folder(run);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("calls"), "").unwrap();
        fs::write(folder.join("kinds"), "ids").unwrap();
        let first = json!({"of": "first", "solved": solved, "calls": calls, "bytes": 10 * calls});
        fs::write(folder.join("tries"), first.to_string()).unwrap();
    }
}

#[test]
fn void_runs_are_left_out_of_both_summaries_and_counted() {
    for (kind, task, [old, new]) in [("plan", "known", ARMS), ("edit", "siblings", ["names", "ids"])] {
        let runs = Runs::new(&format!("summary {kind}"));
        let run = |arm: &str, subject: &str| format!("{kind}/{task}/{arm}/{subject}");
        runs.put(&run(old, "one"), true, 5);
        runs.put(&run(new, "one"), true, 2);
        let clean = formal(&runs.0, &["trial", kind]);
        assert!(clean.contains(&format!("{task}: 1 and 1 subjects")) && !clean.contains("void"), "{clean}");
        runs.put(&run(old, "two"), false, 100);
        runs.put(&run(new, "two"), false, 100);
        assert_ne!(formal(&runs.0, &["trial", kind]), clean);
        let voided = [run(old, "two"), run(new, "two")];
        let said = formal(&runs.0, &["trial", "void", &voided[0], &voided[1]]);
        assert_eq!(said, format!("{}: void\n{}: void", voided[0], voided[1]));
        let wanted = clean.replace("\nchoose: ", "\nleft out: 2 void runs\nchoose: ");
        assert_eq!(formal(&runs.0, &["trial", kind]), wanted);
        // Nothing is left of a task with only void runs in an arm.
        formal(&runs.0, &["trial", "void", &run(new, "one")]);
        let said = formal(&runs.0, &["trial", kind]);
        assert!(said.contains(&format!("{task}: 1 and 0 subjects")), "{said}");
        assert!(said.contains(&format!("{old}: 0 of 0 solved at first, 0 calls, 0 bytes")), "{said}");
        assert!(said.contains("left out: 3 void runs"), "{said}");
    }
}

#[test]
fn voiding_takes_only_runs_that_are_there() {
    let runs = Runs::new("missing");
    runs.put("plan/known/separate/one", true, 1);
    let said = formal(&runs.0, &["trial", "void", "plan/known/separate/one", "plan/known/separate/two"]);
    assert_eq!(said, "error: no trial plan/known/separate/two");
    assert!(!runs.folder("plan/known/separate/one").join("void").exists());
    assert!(!runs.folder("plan/known/separate/two").exists());
}

#[test]
fn a_void_run_can_still_be_judged() {
    let runs = Runs::new("judged");
    let run = "plan/known/separate/one";
    runs.put(run, true, 1);
    let repo = runs.folder(run).join("formal");
    fs::create_dir_all(&repo).unwrap();
    let user = ["-c", "user.name=formal", "-c", "user.email=formal@localhost"];
    let start = [&user[..], &["commit", "-q", "--allow-empty", "-m", "start"]].concat();
    for args in [&["init", "-q"][..], &start] {
        assert!(Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
    }
    formal(&runs.0, &["trial", "void", run]);
    let said = formal(&runs.0, &["trial", "judge", run]);
    assert!(said.starts_with(&format!("{run}: failed: no answer, try 2, first try solved, ")), "{said}");
    assert!(runs.folder(run).join("void").is_file());
}

// Does what a brief says without a model: asks through what the brief names, and chooses nothing by itself.
struct Driver {
    repo: PathBuf,
    look: PathBuf,
    arm: usize,
    is_hasty: bool,
}

impl Driver {
    fn ask(&self, questions: &[String]) -> Vec<Value> {
        let mut call = Command::new(&self.look);
        call.args(["trial", "ask"]).current_dir(&self.repo).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = call.spawn().unwrap();
        let mut asked = child.stdin.take().unwrap();
        questions.iter().for_each(|question| writeln!(asked, "{question}").unwrap());
        drop(asked);
        let answers = BufReader::new(child.stdout.take().unwrap()).lines();
        let answers = answers.map(|line| serde_json::from_str(&line.unwrap()).unwrap()).collect();
        child.wait().unwrap();
        answers
    }

    fn work(&self, names: &[&str], edit: bool, only_commands: bool) -> Value {
        let ids = || -> Vec<Vec<String>> {
            let said = self.ask(&names.iter().map(|name| format!("ids {name}")).collect::<Vec<_>>());
            let lines = |one: &Value| one["answer"].as_str().unwrap_or_default().lines().map(str::to_string).collect();
            said.iter().map(lines).collect()
        };
        let mut found = ids();
        let unknown: Vec<&str> = names.iter().zip(&found).filter(|(_, ids)| ids.is_empty()).map(|(n, _)| *n).collect();
        if !unknown.is_empty() {
            return json!({"unknown": unknown});
        }
        if found.iter().any(|ids| ids.len() > 1) && !self.is_hasty {
            return json!({"choice": found.concat()});
        }
        if edit {
            let file = self.repo.join("src/order.rs");
            let text = fs::read_to_string(&file).unwrap();
            let start = text.lines().find(|line| line.starts_with("fn represent(")).unwrap();
            fs::write(&file, text.replacen(start, &format!("{start}\n    // Kept."), 1)).unwrap();
            if !self.is_hasty {
                found = ids();
            }
        }
        let ids: Vec<&str> = found.iter().map(|ids| ids[0].as_str()).collect();
        let names =
            |rows: &Value| -> Vec<Value> { rows.as_array().unwrap().iter().map(|row| row["name"].clone()).collect() };
        let plans: Vec<Value> = if self.arm == 0 {
            let all = |kind: &str| self.ask(&ids.iter().map(|id| format!("{kind} {id}")).collect::<Vec<_>>());
            let checks = all("checks");
            let tests = if only_commands { vec![json!({}); ids.len()] } else { all("tests") };
            let plan = |((id, checks), tests): ((&&str, Value), Value)| {
                let tests = tests["answer"].get("linked").map(names);
                json!({"id": id, "tests": tests, "checks": checks["answer"]["checks"]})
            };
            ids.iter().zip(checks).zip(tests).map(plan).collect()
        } else {
            let kind = if only_commands { "checks-each" } else { "checks-map" };
            let said = self.ask(&[format!("{kind} {}", ids.join(" "))]).remove(0)["answer"].take();
            let plan = |(at, id): (usize, &&str)| {
                let is_its = |test: &&Value| {
                    let group = &said["groups"][test["group"].as_u64().unwrap() as usize];
                    group.as_array().unwrap().contains(&json!(at))
                };
                let tests = said["tests"].as_array().into_iter().flatten().filter(is_its);
                let plan = &said["plans"][said["plan_ids"][at].as_u64().unwrap_or_default() as usize];
                json!({"id": id, "tests": tests.map(|test| test["name"].clone()).collect::<Vec<_>>(), "checks": plan["checks"]})
            };
            ids.iter().enumerate().map(plan).collect()
        };
        json!({"plans": plans})
    }
}

const TASKS: [(&str, &[&str]); 7] = [
    ("known", &["order::represent", "mutants::added", "record::judged"]),
    ("search", &["order::ended"]),
    ("choice", &["judged"]),
    ("stale", &["order::represent"]),
    ("unknown", &["order::representative"]),
    ("unlinked", &["setup::pack"]),
    ("commands", &["order::represent", "mutants::added"]),
];

// Each task of `trial plan` in both arms on real code, done by a driver that is right, and by one that takes the first.
#[test]
#[ignore = "a measurement"]
fn plan_tasks() {
    if std::env::var_os("FORMAL_LONG").is_none() {
        return;
    }
    let cache = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/bench/cache");
    _ = fs::remove_dir_all(&cache);
    let (mut solved, mut calls, mut bytes) = ([0; 2], [0; 2], [0; 2]);
    for (task, names) in TASKS {
        for (arm, name) in ARMS.iter().enumerate() {
            for is_hasty in [false, true] {
                if is_hasty && !["choice", "stale"].contains(&task) {
                    continue;
                }
                let subject = if is_hasty { "hasty" } else { "driver" };
                let run = format!("plan/{task}/{name}/{subject}");
                let brief = formal(&cache, &["trial", "plan", task, name, subject]);
                assert!(brief.ends_with(&format!("\njudge: cargo formal trial judge {run}")), "{brief}");
                let folder = cache.join("formal/trials").join(&run);
                let driver = Driver { repo: folder.join("formal"), look: folder.join("look"), arm, is_hasty };
                let answer = driver.work(names, task == "stale", task == "commands");
                fs::write(folder.join("answer.json"), answer.to_string()).unwrap();
                let said = formal(&cache, &["trial", "judge", &run]);
                println!("answered {run} = {}", said.split(", ").next().unwrap());
                assert_eq!(said.starts_with(&format!("{run}: solved: ")), !is_hasty, "{said}");
                if !is_hasty {
                    let number = |unit: &str| -> usize {
                        let words = said.split(", ").find(|part| part.contains(unit)).unwrap();
                        words.split(' ').next().unwrap().parse().unwrap()
                    };
                    solved[arm] += 1;
                    calls[arm] += number(" calls in ");
                    bytes[arm] += number(" bytes");
                }
            }
        }
    }
    for (arm, name) in ARMS.iter().enumerate() {
        println!("answered plan.{name}.solved = {} of {}", solved[arm], TASKS.len());
        println!("measured plan.{name}.calls {} calls", calls[arm]);
        println!("measured plan.{name}.bytes {} bytes", bytes[arm]);
    }
    println!("{}", formal(&cache, &["trial", "plan"]));
}
