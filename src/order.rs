use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, digest, output, write};

const KEPT: &str = "target/weaken-order";

// What the tests said of each mistake when all of them ran: `F`ailed, passed (`.`), or didn't end (`?`).
#[derive(Serialize, Deserialize)]
struct Order {
    toolchain: String,
    tests: String,
    first: Vec<String>,
    mistakes: Vec<String>,
    seen: BTreeMap<String, (u64, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub test: String,
    pub passed: bool,
    pub ms: u64,
}

pub fn ended(line: &str) -> Option<Ended> {
    let (test, result) = line.strip_prefix("test ")?.rsplit_once(" ... ")?;
    let passed = result == "ok";
    let test = test.strip_suffix(" - should panic").unwrap_or(test).to_string();
    (passed || result == "FAILED").then_some(Ended { test, passed, ms: 0 })
}

fn listed(tests: impl Iterator<Item = Ended>) -> String {
    let mut names: Vec<String> = tests.map(|ended| ended.test).collect();
    names.sort_unstable();
    digest(names)
}

fn toolchain(folder: &Path) -> Result<String> {
    Ok(digest(output(Command::new("rustc").current_dir(folder).arg("-vV"))?))
}

// The tests to run before all others; none if they were chosen for other tests or by another compiler.
pub fn first(folder: &Path, said: &str) -> Vec<String> {
    let Ok(kept) = fs::read_to_string(KEPT) else { return Vec::new() };
    toolchain(folder).ok().and_then(|toolchain| usable(&kept, said, &toolchain)).unwrap_or_default()
}

fn usable(kept: &str, said: &str, toolchain: &str) -> Option<Vec<String>> {
    let kept: Order = serde_json::from_str(kept).ok()?;
    let tests = listed(said.lines().filter_map(ended));
    (kept.toolchain == toolchain && kept.tests == tests).then_some(kept.first)
}

pub fn keep(folder: &Path, all: &BTreeMap<usize, Vec<Ended>>, name: impl Fn(usize) -> String) -> Result<Value> {
    _ = fs::remove_file(KEPT);
    let as_is = all.get(&0).ok_or(fault!("no_tests_ran"))?;
    let tried: Vec<_> = all.iter().filter(|(mistake, ended)| **mistake > 0 && !ended.is_empty()).collect();
    let mut seen = BTreeMap::new();
    for Ended { test, .. } in as_is {
        let ms = usual(all.values().flatten().filter(|ended| ended.test == *test).map(|ended| ended.ms));
        let of = |ended: &Vec<Ended>| {
            let mut here = ended.iter().filter(|ended| ended.test == *test).peekable();
            if here.peek().is_none() {
                '?'
            } else if here.all(|ended| ended.passed) {
                '.'
            } else {
                'F'
            }
        };
        seen.insert(test.clone(), (ms, tried.iter().map(|(_, ended)| of(ended)).collect::<String>()));
    }
    let first = represent(&seen);
    let said = json!({"ok":true,"first":first.len(),"tests":seen.len(),"mistakes":tried.len(),"kept":KEPT});
    let tests = listed(as_is.iter().cloned());
    let mistakes = tried.iter().map(|(mistake, _)| name(**mistake)).collect();
    let order = Order { toolchain: toolchain(folder)?, tests, first, mistakes, seen };
    write(Path::new(KEPT), serde_json::to_string(&order)?)?;
    Ok(said)
}

// A line that a busy machine reads late makes one test look slow and the next one fast, but not in most runs.
fn usual(times: impl Iterator<Item = u64>) -> u64 {
    let mut times: Vec<u64> = times.collect();
    times.sort_unstable();
    times.get(times.len() / 2).copied().unwrap_or_default()
}

// Of the tests that notice the same mistakes, the fastest.
fn represent(seen: &BTreeMap<String, (u64, String)>) -> Vec<String> {
    let mut fastest = BTreeMap::<&str, (u64, &String)>::new();
    for (test, (ms, vector)) in seen.iter().filter(|(_, (_, vector))| vector.contains('F')) {
        let best = fastest.entry(vector).or_insert((*ms, test));
        *best = (*best).min((*ms, test));
    }
    fastest.into_values().map(|(_, test)| test.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_of_equal_tests_represents_them() {
        let seen = [("a", 9, "F."), ("b", 2, "F."), ("c", 1, ".."), ("d", 5, "F?"), ("e", 7, "?F"), ("f", 0, "?.")];
        let seen = seen.map(|(test, ms, vector)| (test.to_string(), (ms, vector.to_string()))).into();
        assert_eq!(represent(&seen), ["e", "b", "d"], "by what they see");
        assert_eq!((usual([0, 90, 10, 11, 12].into_iter()), usual([].into_iter())), (11, 0), "two were read late");
    }

    #[test]
    fn other_tests_or_another_compiler_make_an_order_useless() {
        let said = "test b ... ok\ntest a ... ok\ntest c ... ignored";
        let kept = |toolchain: &str| {
            let order = Order {
                toolchain: toolchain.into(),
                tests: listed(said.lines().filter_map(ended)),
                first: vec!["b".into()],
                mistakes: Vec::new(),
                seen: BTreeMap::new(),
            };
            serde_json::to_string(&order).unwrap()
        };
        let same = Some(vec!["b".to_string()]);
        assert_eq!(usable(&kept("x"), said, "x"), same);
        assert_eq!(usable(&kept("x"), "test a ... ok\ntest b ... ok", "x"), same, "in any order");
        assert_eq!(usable(&kept("y"), said, "x"), None);
        assert_eq!(usable("{", said, "x"), None);
        for said in ["test a ... ok", "test a ... ok\ntest new ... ok", "test a ... ok\ntest b ... ok\ntest new ... ok"]
        {
            assert_eq!(usable(&kept("x"), said, "x"), None, "{said}");
        }
    }

    #[test]
    fn only_tests_that_ended_have_a_result() {
        let read = |line: &str| ended(line).map(|ended| (ended.test, ended.passed));
        assert_eq!(read("test a::b ... ok"), Some(("a::b".into(), true)));
        assert_eq!(read("test a - should panic ... FAILED"), Some(("a".into(), false)));
        assert_eq!(read("test src/a.rs - a (line 3) ... ok"), Some(("src/a.rs - a (line 3)".into(), true)));
        for line in ["test a ... ignored, slow", "test a ... ", "test a has been running for over 60 seconds"] {
            assert_eq!(read(line), None);
        }
    }
}
