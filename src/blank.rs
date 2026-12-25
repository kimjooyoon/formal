use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use serde_json::{Value, json};

use crate::fault::fault;
use crate::subject::{Subject, Verdict, apply, bench, commit, copy, counted, run, tell_flaky};
use crate::{Result, git, ship, write};

const HIDDEN: [(&str, &str); 2] =
    [("checks_map", include_str!("blank/checks_map.txt")), ("symbols", include_str!("blank/symbols.txt"))];
const GRAPH: &str = "spec/graph.json";

type Texts = BTreeMap<String, String>;

// Cases of one file of one commit; it stays the same, so that attempts can be compared, and has none of what is hidden.
#[derive(Deserialize)]
struct Set {
    commit: String,
    file: String,
    hidden: String,
    request: String,
    // Tests that say what the blanked bodies do: a case without them leaves only the callers and the graph to read.
    restating: BTreeMap<String, Vec<String>>,
    cases: Vec<Case>,
    // Name, right and wrong code.
    #[cfg_attr(not(test), allow(dead_code))]
    mistakes: Vec<[String; 3]>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    blank: Vec<String>,
    #[serde(default)]
    withheld: bool,
}

fn sets() -> Result<Vec<Set>> {
    Ok(serde_json::from_str(include_str!("blank/cases.json"))?)
}

fn case<'a>(sets: &'a [Set], name: &str) -> Result<(&'a Set, &'a Case)> {
    let all = || sets.iter().flat_map(|set| set.cases.iter().map(move |case| (set, case)));
    let names = || all().map(|(_, case)| case.name.as_str()).collect::<Vec<_>>();
    all().find(|(_, case)| case.name == name).ok_or_else(|| fault!("no_case", "case": name, "cases": names()))
}

impl Set {
    fn original(&self, file: &str) -> Result<String> {
        Ok(git(Path::new("."), &["show", &format!("{}:{file}", self.commit)])? + "\n")
    }

    fn withheld(&self, case: &Case) -> impl Iterator<Item = (&String, &Vec<String>)> {
        self.restating.iter().filter(|_| case.withheld)
    }

    // The files that a subject gets otherwise than they were.
    fn changed(&self, case: &Case) -> Result<Texts> {
        let mut texts = Texts::from([(self.file.clone(), blank(&self.original(&self.file)?, &case.blank)?)]);
        for (file, tests) in self.withheld(case) {
            let text = texts.remove(file).map_or_else(|| self.original(file), Ok)?;
            let text = tests.iter().try_fold(text, |text, test| without(&text, test))?;
            texts.insert(file.clone(), if text.contains("fn ") { text } else { String::new() });
            let mut graph = texts.remove(GRAPH).map_or_else(|| self.original(GRAPH), Ok)?;
            for test in tests {
                let anchor = format!("\"{file}#{test}\"");
                for one in [format!(",{anchor}"), format!("{anchor},"), anchor] {
                    graph = graph.replace(&one, "");
                }
            }
            texts.insert(GRAPH.into(), graph);
        }
        Ok(texts)
    }

    fn put(&self, case: &Case, folder: &Path) -> Result<()> {
        copy(&self.commit, folder)?;
        self.changed(case)?.iter().try_for_each(|(file, text)| write(&folder.join(file), text))?;
        commit(folder)
    }

    fn verdict(&self, case: &Case, patch: &str, place: &Path, is_whole: bool) -> Result<Verdict> {
        self.put(case, place)?;
        self.graded(case, patch, place, is_whole)
    }

    // In the copy that the subject got.
    fn graded(&self, case: &Case, patch: &str, place: &Path, is_whole: bool) -> Result<Verdict> {
        let rejected = |why: Value| Ok(Verdict::rejected(why, patch));
        let file = place.join(&self.file);
        let blanked = fs::read_to_string(&file)?;
        if let Some(why) = apply(place, patch)? {
            return rejected(why);
        }
        let changed = git(place, &["status", "--porcelain", "--untracked-files=all"])?;
        let mut others = changed.lines().filter_map(|line| line.trim_start().split_once(' '));
        if let Some((_, other)) = others.find(|(_, file)| file.trim() != self.file) {
            return rejected(json!({"rejected":"changes_others","file":other.trim()}));
        }
        let text = fs::read_to_string(&file)?;
        // The tests stand in the same file.
        if !blank(&text, &case.blank).is_ok_and(|text| text == blanked) {
            return rejected(json!({"rejected":"changes_more"}));
        }
        for other in self.changed(case)?.keys() {
            write(&place.join(other), self.original(other)?)?;
        }
        let text = filled(&self.original(&self.file)?, &text, &case.blank)?;
        let hidden = HIDDEN.iter().find(|(name, _)| *name == self.hidden).ok_or(fault!("no_hidden_tests"))?.1;
        write(&file, text.clone() + hidden)?;
        let Some(hidden) = run(place, &["test", "--lib"], &["hidden::"])? else {
            return rejected(json!({"rejected":"not_compiled"}));
        };
        let is_open = |name: &str| name.contains("hidden::unspecified_");
        let known = hidden.tests.iter().filter(|(name, _)| !is_open(name));
        let mut is_solved = known.clone().all(|(_, passed)| *passed);
        let mut said = json!({"hidden":counted(known),"depth":case.blank.len()});
        let mut unsteady = hidden.flaky;
        if is_whole {
            write(&file, text)?;
            let all = run(place, &["test", "--no-fail-fast"], &[])?.ok_or(fault!("not_compiled"))?;
            is_solved &= all.tests.values().all(|passed| *passed);
            said["tests"] = counted(all.tests.iter());
            unsteady.extend(all.flaky);
        }
        let open = hidden.tests.iter().filter(|(name, _)| is_open(name));
        said["unspecified"] = counted(open);
        tell_flaky(&mut said, unsteady);
        Ok(Verdict { is_solved, said, of: patch.into() })
    }
}

// The lines of a function: its first one, that with the opening brace and that with the closing one.
fn function(lines: &[&str], start: &str) -> Result<(usize, usize, usize)> {
    let is_start = |line: &&str| {
        let line = line.trim_start();
        ["", "pub ", "pub(super) ", "pub(crate) "]
            .iter()
            .any(|seen| line.strip_prefix(seen).is_some_and(|line| line.starts_with(start)))
    };
    let all: Vec<usize> = (0..lines.len()).filter(|at| is_start(&lines[*at])).collect();
    let [first] = all[..] else { return Err(fault!("not_one_place", "start": start, "places": all.len())) };
    let indent = &lines[first][..lines[first].len() - lines[first].trim_start().len()];
    let open = (first..lines.len()).find(|at| lines[*at].ends_with('{')).ok_or(fault!("no_body", "start": start))?;
    let end = format!("{indent}}}");
    let close = (open..lines.len()).find(|at| lines[*at] == end).ok_or(fault!("no_end", "start": start))?;
    Ok((first, open, close))
}

fn blank(text: &str, starts: &[String]) -> Result<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    for start in starts {
        let (_, open, close) = function(&lines, start)?;
        lines.splice(open + 1..close, ["        todo!()"]);
    }
    Ok(lines.join("\n") + "\n")
}

// The first text with the bodies of the second one.
fn filled(text: &str, from: &str, starts: &[String]) -> Result<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    let from: Vec<&str> = from.lines().collect();
    for start in starts {
        let (_, open, close) = function(&lines, start)?;
        let (_, first, last) = function(&from, start)?;
        lines.splice(open + 1..close, from[first + 1..last].iter().copied());
    }
    Ok(lines.join("\n") + "\n")
}

// Without a function, its attributes and comments, and an empty line beside it.
fn without(text: &str, start: &str) -> Result<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    let (mut first, _, mut close) = function(&lines, start)?;
    let is_above = |line: &str| ["#[", "//"].iter().any(|mark| line.trim_start().starts_with(mark));
    while first > 0 && is_above(lines[first - 1]) {
        first -= 1;
    }
    if first > 0 && lines[first - 1].is_empty() {
        first -= 1;
    } else if lines.get(close + 1).is_some_and(|line| line.is_empty()) {
        close += 1;
    }
    lines.drain(first..=close);
    Ok(lines.join("\n") + "\n")
}

pub fn list() -> Result<Value> {
    let of = |set: Set| {
        let case = |case: &Case| json!({"case":case.name,"depth":case.blank.len(),"withheld":case.withheld});
        let tests = set.restating.iter().map(|(file, tests)| {
            let names = tests.iter().map(|test| test.trim_start_matches("fn ").trim_end_matches('('));
            (file, names.collect::<Vec<_>>())
        });
        let (cases, tests): (Vec<_>, BTreeMap<_, _>) = (set.cases.iter().map(case).collect(), tests.collect());
        json!({"file":set.file,"cases":cases,"withheld":tests})
    };
    Ok(sets()?.into_iter().map(of).collect())
}

pub fn start(name: &str, subject: Option<&str>) -> Result<Value> {
    let sets = sets()?;
    let (set, case) = case(&sets, name)?;
    let subject = Subject::new(&format!("blank/{name}"), subject, &[], |repo| set.put(case, repo))?;
    Ok(subject.brief(format!(
        "Work only in {}, keep files of your own only in {}, run what you build there only with XDG_CACHE_HOME={}, and read nothing of any other copy of {}. {}",
        subject.repo().display(),
        subject.file("own").display(),
        subject.file("cache").display(),
        ship::TOOL,
        set.request.replace("FILE", &set.file)
    )))
}

pub fn judge(name: &str, subject: &Subject) -> Result<Verdict> {
    let sets = sets()?;
    let (set, case) = case(&sets, name)?;
    set.verdict(case, &subject.patch(&[])?, &bench(&set.commit)?, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subject::diff;

    const TEXT: &str = "impl A {\n    pub fn one(\n        a: u8,\n    ) -> u8 {\n        if a {\n        }\n        a\n    }\n\n    // Two.\n    #[test]\n    fn two() {\n        x\n    }\n}\n";

    #[test]
    fn only_the_body_is_blanked() {
        let one = ["fn one(".to_string()];
        let blanked = blank(TEXT, &one).unwrap();
        assert_eq!(blanked, TEXT.replace("        if a {\n        }\n        a\n", "        todo!()\n"));
        assert!(blank(TEXT, &["fn none(".into()]).is_err());
        assert!(blank(&TEXT.repeat(2), &["fn two(".into()]).is_err());
        assert_eq!(filled(&blanked, TEXT, &one).unwrap(), TEXT);
    }

    #[test]
    fn a_patch_that_does_more_than_fill_the_bodies_solves_nothing() {
        let folder = crate::tests::folder("graded");
        let body = "fn one() {\n    todo!()\n}\n";
        let put = |file: &str, text: &str| fs::write(folder.join(file), text).unwrap();
        git(&folder, &["init", "-q"]).unwrap();
        for (file, text) in [(".gitignore", "target/\n"), ("a.rs", body), ("b.rs", "b\n")] {
            put(file, text);
        }
        commit(&folder).unwrap();
        let set = Set {
            commit: String::new(),
            file: "a.rs".into(),
            hidden: String::new(),
            request: String::new(),
            restating: BTreeMap::new(),
            cases: Vec::new(),
            mistakes: Vec::new(),
        };
        let case = Case { name: "one".into(), blank: vec!["fn one(".into()], withheld: false };
        let changed = |file: &str, text: &str| {
            put(file, text);
            let patch = diff(&folder, &[]).unwrap();
            git(&folder, &["checkout", "-q", "."]).unwrap();
            patch
        };
        for (patch, why) in [
            ("no patch\n".into(), "patch"),
            (changed("b.rs", "c\n"), "changes_others"),
            (changed("a.rs", &format!("{body}#[test]\nfn two() {{}}\n")), "changes_more"),
        ] {
            let Verdict { is_solved, said, .. } = set.graded(&case, &patch, &folder, true).unwrap();
            assert!(!is_solved && said["rejected"] == why, "{why}: {said}");
            git(&folder, &["checkout", "-q", "."]).unwrap();
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_is_withheld_leaves_nothing_behind() {
        let two = "\n    // Two.\n    #[test]\n    fn two() {\n        x\n    }\n";
        assert_eq!(without(TEXT, "fn two(").unwrap(), TEXT.replace(two, ""));
        for set in sets().unwrap() {
            assert!(HIDDEN.iter().any(|(name, _)| *name == set.hidden));
            assert!(set.cases.iter().any(|case| case.withheld) && !set.mistakes.is_empty());
        }
    }

    // What is said of the blanked copies, of what stood there before, and of each planted mistake.
    #[test]
    #[ignore = "a measurement"]
    fn blanks() {
        if std::env::var_os("FORMAL_LONG").is_none() {
            return;
        }
        for set in sets().unwrap() {
            let place = Path::new("target/bench").join(&set.commit).join(ship::TOOL);
            let original = set.original(&set.file).unwrap();
            // As a subject would hand it in: the bodies of `text` in what it got.
            let patch = |case: &Case, text: &str| {
                set.put(case, &place).unwrap();
                let got = fs::read_to_string(place.join(&set.file)).unwrap();
                write(&place.join(&set.file), filled(&got, text, &case.blank).unwrap()).unwrap();
                diff(&place, &[]).unwrap()
            };
            let judge = |case: &Case, patch: &str, is_whole| set.verdict(case, patch, &place, is_whole).unwrap();
            let deepest = set.cases.iter().max_by_key(|case| case.blank.len()).unwrap();
            for case in &set.cases {
                let Verdict { is_solved, said, .. } = judge(case, "", false);
                assert!(!is_solved && said["hidden"].is_object(), "{}: {said}", case.name);
                println!("answered blank.{} = {said}", case.name);
                let Verdict { is_solved, said, .. } = judge(case, &patch(case, &original), std::ptr::eq(case, deepest));
                assert!(is_solved, "{}: {said}", case.name);
                println!("answered restored.{} = {said}", case.name);
            }
            for [name, right, wrong] in &set.mistakes {
                assert_eq!(original.matches(right).count(), 1, "{name}");
                let Verdict { is_solved, said, .. } =
                    judge(deepest, &patch(deepest, &original.replace(right, wrong)), false);
                assert!(!is_solved && said["hidden"].is_object(), "{name}: {said}");
                println!("answered mistake.{name} = {said}");
            }
            let first = deepest.blank[0].trim_end_matches('(');
            let renamed = |from: &str, to: &str| {
                set.put(deepest, &place).unwrap();
                let got = fs::read_to_string(place.join(&set.file)).unwrap();
                write(&place.join(&set.file), got.replacen(from, to, 1)).unwrap();
                diff(&place, &[]).unwrap()
            };
            for (name, patch, why) in [
                ("more", renamed(first, &format!("// More.\n    {first}")), "changes_more"),
                ("syntax", renamed("todo!()", "let"), "not_compiled"),
            ] {
                let said = judge(deepest, &patch, false).said;
                assert_eq!(said["rejected"], why, "{name}: {said}");
                println!("answered rejected.{}.{name} = {said}", set.hidden);
            }
        }
    }
}
