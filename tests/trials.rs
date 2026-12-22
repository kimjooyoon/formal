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
