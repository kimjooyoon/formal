use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::Deserialize;

use crate::{Result, Scratch, git, output, setup, ship, write};

const HIDDEN: &str = include_str!("blank/checks_map.txt");
const SHOWN: usize = 3;

// The commit stays the same, so that attempts can be compared; it has none of what is hidden.
#[derive(Deserialize)]
struct Cases {
    commit: String,
    file: String,
    request: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    blank: Vec<String>,
}

impl Cases {
    fn read() -> Result<Cases> {
        Ok(serde_json::from_str(include_str!("blank/cases.json"))?)
    }

    fn case(&self, name: &str) -> Result<&Case> {
        let names = || self.cases.iter().map(|case| case.name.as_str()).collect::<Vec<_>>().join(" ");
        self.cases.iter().find(|case| case.name == name).ok_or_else(|| format!("no case {name}: {}", names()).into())
    }

    // A repository of its own, without the history that would tell what stood there.
    fn copy(&self, case: &Case, folder: &Path) -> Result<()> {
        if folder.join(".git").exists() {
            git(folder, &["checkout", "-q", "--force", "HEAD"])?;
            git(folder, &["clean", "-q", "-fd"])?;
        } else {
            fs::create_dir_all(folder)?;
            let archive = folder.join("archive.tar");
            git(Path::new("."), &["archive", "-o", &archive.display().to_string(), &self.commit])?;
            output(Command::new("tar").current_dir(folder).args(["-xf", "archive.tar"]))?;
            fs::remove_file(archive)?;
            git(folder, &["init", "-q", "-b", "main"])?;
        }
        let file = folder.join(&self.file);
        let original = git(Path::new("."), &["show", &format!("{}:{}", self.commit, self.file)])? + "\n";
        write(&file, blank(&original, &case.blank)?)?;
        git(folder, &["add", "-A"])?;
        let user = ["-c", "user.name=formal", "-c", "user.email=formal@localhost"];
        git(folder, &[&user[..], &["commit", "-q", "--allow-empty", "-m", "blank"]].concat())?;
        setup::link(folder)
    }
}

fn blank(text: &str, starts: &[String]) -> Result<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    for start in starts {
        let is_start = |line: &&str| line.trim_start().trim_start_matches("pub ").starts_with(start.as_str());
        let all: Vec<usize> = (0..lines.len()).filter(|at| is_start(&lines[*at])).collect();
        let [first] = all[..] else { return Err(format!("{start}: {} places", all.len()).into()) };
        let indent = &lines[first][..lines[first].len() - lines[first].trim_start().len()];
        let open = (first..lines.len()).find(|at| lines[*at].ends_with('{')).ok_or("no body")?;
        let end = format!("{indent}}}");
        let close = (open..lines.len()).find(|at| lines[*at] == end).ok_or("no end")?;
        lines.splice(open + 1..close, ["        todo!()"]);
    }
    Ok(lines.join("\n") + "\n")
}

fn home() -> Result<PathBuf> {
    Ok(setup::cache()?.join("trials/blanks"))
}

pub fn list() -> Result<String> {
    let cases = Cases::read()?.cases;
    Ok(cases.iter().map(|case| format!("{} depth {}", case.name, case.blank.len())).collect::<Vec<_>>().join("\n"))
}

pub fn start(name: &str) -> Result<String> {
    let cases = Cases::read()?;
    let case = cases.case(name)?;
    let (folder, tried) = (home()?.join(name), home()?.join(format!("{name}.tries")));
    if folder.exists() {
        fs::remove_dir_all(&folder)?;
    }
    cases.copy(case, &folder)?;
    fs::write(tried, "")?;
    let judge = format!("git diff > {name}.patch; cargo formal trial judge {name}.patch");
    Ok(format!("{}\n{}\n{judge}", folder.display(), cases.request.replace("FILE", &cases.file)))
}

pub fn judge(patches: &[PathBuf]) -> Result<String> {
    let cases = Cases::read()?;
    let place = home()?.join("judge");
    let _held = ship::wait_for(&place.with_extension("lock"), "another judge")?;
    let mut lines = Vec::new();
    for path in patches {
        let name = path.file_stem().and_then(|name| name.to_str()).ok_or("no name")?;
        let case = cases.case(name)?;
        let patch = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let tried = home()?.join(format!("{name}.tries"));
        let since = fs::metadata(&tried).and_then(|about| about.created()).ok();
        let verdict = cases.verdict(case, &patch, &place, true)?;
        let tries = fs::read_to_string(&tried).unwrap_or_default() + &verdict + "\n";
        write(&tried, &tries)?;
        let since = since.and_then(|since| Some(format!(", {} s after the start", since.elapsed().ok()?.as_secs())));
        let (depth, count) = (case.blank.len(), tries.lines().count());
        lines.push(format!("{name}: {verdict}, depth {depth}, try {count}{}", since.unwrap_or_default()));
    }
    Ok(lines.join("\n"))
}

impl Cases {
    fn verdict(&self, case: &Case, patch: &str, place: &Path, is_whole: bool) -> Result<String> {
        self.copy(case, place)?;
        let file = place.join(&self.file);
        let blanked = fs::read_to_string(&file)?;
        if !patch.trim().is_empty() {
            let at = place.join("target/patch");
            write(&at, patch)?;
            if let Err(error) = git(place, &["apply", "target/patch"]) {
                return Ok(format!("rejected: {}", error.to_string().lines().last().unwrap_or_default()));
            }
        }
        let changed = git(place, &["status", "--porcelain", "--untracked-files=all"])?;
        if let Some(other) = changed
            .lines()
            .filter_map(|line| line.trim_start().split_once(' '))
            .map(|(_, file)| file.trim())
            .find(|file| *file != self.file)
        {
            return Ok(format!("rejected: changes {other}"));
        }
        let text = fs::read_to_string(&file)?;
        // The tests stand in the same file.
        if !blank(&text, &case.blank).is_ok_and(|text| text == blanked) {
            return Ok("rejected: changes more than the blanks".into());
        }
        write(&file, text.clone() + HIDDEN)?;
        let hidden = run(place, &["test", "--lib", "hidden::"])?;
        let Some(hidden) = hidden else { return Ok("rejected: doesn't compile".into()) };
        let (open, known): (BTreeMap<_, _>, BTreeMap<_, _>) =
            hidden.iter().partition(|(name, _)| name.contains("hidden::unspecified_"));
        let mut verdict = format!("hidden {}", counted(&known));
        if is_whole {
            write(&file, text)?;
            let all = run(place, &["test", "--no-fail-fast"])?.ok_or("it compiled before")?;
            verdict += &format!(", tests {}", counted(&all.iter().collect()));
        }
        let is_solved = !verdict.contains('[');
        Ok(format!("{}: {verdict}, unspecified {}", if is_solved { "solved" } else { "failed" }, counted(&open)))
    }
}

fn counted(tests: &BTreeMap<&String, &bool>) -> String {
    let failed: Vec<&str> = tests.iter().filter(|(_, passed)| !**passed).map(|(name, _)| name.as_str()).collect();
    let count = format!("{}/{}", tests.len() - failed.len(), tests.len());
    if failed.is_empty() { count } else { format!("{count} [{}]", failed[..failed.len().min(SHOWN)].join(", ")) }
}

// Each test and whether it passed, or none if the code doesn't compile.
fn run(place: &Path, args: &[&str]) -> Result<Option<BTreeMap<String, bool>>> {
    let start = Instant::now();
    let mut command = crate::cargo(place, &[], args);
    let _scratch = Scratch::new(place, "judge", &mut command)?;
    let said = command.env_remove("FORMAL_ROOT").output()?;
    crate::record::record("judge", place, Some(start.elapsed().as_secs_f32()));
    let tests = String::from_utf8_lossy(&said.stdout)
        .lines()
        .filter_map(crate::order::ended)
        .map(|ended| (ended.test, ended.passed))
        .collect::<BTreeMap<_, _>>();
    Ok((!tests.is_empty()).then_some(tests))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_body_is_blanked() {
        let text = "impl A {\n    pub fn one(\n        a: u8,\n    ) -> u8 {\n        if a {\n        }\n        a\n    }\n\n    fn two() {\n        x\n    }\n}\n";
        let blanked = blank(text, &["fn one(".into()]).unwrap();
        assert_eq!(
            blanked,
            "impl A {\n    pub fn one(\n        a: u8,\n    ) -> u8 {\n        todo!()\n    }\n\n    fn two() {\n        x\n    }\n}\n"
        );
        assert!(blank(text, &["fn none(".into()]).is_err() && blank(&text.repeat(2), &["fn two(".into()]).is_err());
    }

    #[test]
    fn failed_tests_are_named() {
        let tests: BTreeMap<String, bool> =
            [("a", true), ("b", false), ("c", false)].map(|(a, b)| (a.into(), b)).into();
        assert_eq!(counted(&tests.iter().collect()), "1/3 [b, c]");
        assert_eq!(counted(&tests.iter().filter(|(_, passed)| **passed).collect()), "1/1");
    }

    // What the original says of the blanked copies, of what stood there before, and of the three mistakes of issue 14.
    #[test]
    #[ignore = "a measurement"]
    fn blanks() {
        if std::env::var_os("FORMAL_LONG").is_none() {
            return;
        }
        let cases = Cases::read().unwrap();
        let place = crate::tests::folder("blanks");
        let original = git(Path::new("."), &["show", &format!("{}:{}", cases.commit, cases.file)]).unwrap() + "\n";
        let patch = |case: &Case, to: &str| {
            cases.copy(case, &place).unwrap();
            write(&place.join(&cases.file), to).unwrap();
            git(&place, &["diff"]).unwrap() + "\n"
        };
        for case in &cases.cases {
            let verdict = cases.verdict(case, "", &place, false).unwrap();
            assert!(verdict.starts_with("failed: hidden ") && !verdict.contains("compile"), "{}: {verdict}", case.name);
            println!("answered blank.{} = {verdict}", case.name);
            let restored = cases.verdict(case, &patch(case, &original), &place, case.name == "all").unwrap();
            assert!(restored.starts_with("solved: "), "{}: {restored}", case.name);
            println!("answered restored.{} = {restored}", case.name);
        }
        let all = cases.case("all").unwrap();
        for (name, right, wrong) in [
            ("offset", "&inputs[offset + bits", "&inputs[bits"),
            (
                "repeated",
                "inputs[positions[name]].push(i);",
                "if inputs[positions[name]].is_empty() { inputs[positions[name]].push(i) }",
            ),
            ("links", "links.entry(at).or_default().push((offset, bits));", "_ = (&links, offset);"),
        ] {
            assert_eq!(original.matches(right).count(), 1, "{name}");
            let verdict = cases.verdict(all, &patch(all, &original.replace(right, wrong)), &place, false).unwrap();
            assert!(verdict.starts_with("failed: hidden "), "{name}: {verdict}");
            println!("answered mistake.{name} = {verdict}");
        }
        let tests = original.replace("fn small() -> Map {", "fn small() -> Map {\n        // Easier.");
        for (name, text, why) in [
            ("more", tests.as_str(), "changes more"),
            ("syntax", &original.replacen("let mut seen", "let mut", 1), "doesn't compile"),
        ] {
            let verdict = cases.verdict(all, &patch(all, text), &place, false).unwrap();
            assert!(verdict.starts_with(&format!("rejected: {why}")), "{name}: {verdict}");
            println!("answered rejected.{name} = {verdict}");
        }
        fs::remove_dir_all(place).unwrap();
    }
}
