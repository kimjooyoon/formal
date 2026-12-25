use std::fs;
use std::path::Path;

use crate::ship::{Ci, TOOL, github_name, sources};
use crate::{Result, files, rules};

pub const WORKFLOWS: &str = ".github/workflows";

// The workflows run the action of the commit that is in the lock file, and know the sum of the tool built from it.
pub fn pin(folder: &Path) -> Result<()> {
    let workflows = folder.join(WORKFLOWS);
    let lock = fs::read_to_string(folder.join("Cargo.lock"))?;
    let Some((address, commit)) = sources(&lock).remove(TOOL).filter(|_| workflows.is_dir()) else { return Ok(()) };
    let Some(repo) = github_name(address.split('?').next().unwrap_or_default()) else { return Ok(()) };
    let action = format!("uses: {repo}@");
    let mut built = None;
    for path in [files(&workflows, "yml")?, files(&workflows, "yaml")?].concat() {
        let text = fs::read_to_string(&path)?;
        let now = pinned(&text, &action, &commit, &mut || {
            built.get_or_insert_with(|| sum(&Ci::at(repo, commit.clone()))).clone()
        });
        if now != text {
            fs::write(path, now)?;
        }
    }
    Ok(())
}

fn pinned(text: &str, action: &str, commit: &str, sum: &mut dyn FnMut() -> Option<String>) -> String {
    let mut lines = text.lines().peekable();
    let mut done = String::new();
    while let Some(line) = lines.next() {
        let Some((before, of)) = line.split_once(action).filter(|(before, _)| ["", "-"].contains(&before.trim()))
        else {
            done += &format!("{line}\n");
            continue;
        };
        done += &format!("{before}{action}{commit}\n");
        let mut rest = lines.clone();
        let is_with = rest.next().is_some_and(|line| line.trim() == "with:");
        let known = rest.next().and_then(|line| line.trim().strip_prefix("sha256: ")).filter(|_| is_with);
        if known.is_some() {
            lines = rest;
        }
        let sum = known.filter(|_| of == commit).map(str::to_string).or_else(&mut *sum);
        if let Some(sum) = sum {
            let column = " ".repeat(before.len());
            done += &format!("{column}with:\n{column}  sha256: {sum}\n");
        }
    }
    done
}

// As the workflow that built the tool said it. A release can be changed later, the log of a run can't.
fn sum(ci: &Ci) -> Option<String> {
    let of_main = ["--workflow", "tool.yml", "--event", "push", "--branch", rules::BASE_BRANCH, "--status", "success"];
    let list =
        [&["run", "list", "--commit", &ci.head], &of_main[..], &["--json", "databaseId", "--jq", ".[0].databaseId"]];
    let run: u64 = ci.gh(&list.concat()).ok()?.parse().ok()?;
    let log = ci.gh(&["run", "view", &run.to_string(), "--log"]).ok()?;
    let name = format!("{TOOL}-{}-Linux-X64", ci.head);
    log.lines().find_map(|line| {
        let mut words = line.split_whitespace().rev();
        let sum = words.next().filter(|word| *word == name).and_then(|_| words.next())?;
        (sum.len() == 64 && sum.bytes().all(|c| c.is_ascii_hexdigit())).then(|| sum.to_string())
    })
}

#[test]
fn only_the_action_is_pinned() {
    let of = |uses: &str| format!("steps:\n  - uses: a/checkout@v1\n    with:\n      sha256: 1\n{uses}  - run: b\n");
    let pin =
        |text: &str, sum: Option<&str>| pinned(&of(text), "uses: o/formal@", "new", &mut || sum.map(str::to_string));
    let known = |commit: &str, sum: &str| format!("  - uses: o/formal@{commit}\n    with:\n      sha256: {sum}\n");
    assert_eq!(pin("  - uses: o/formal@main\n", Some("2")), of(&known("new", "2")));
    assert_eq!(pin(&known("old", "1"), Some("2")), of(&known("new", "2")));
    assert_eq!(pin(&known("old", "1"), None), of("  - uses: o/formal@new\n"));
    assert_eq!(pin(&known("new", "1"), None), of(&known("new", "1")));
    let named = |commit: &str| format!("  - name: x\n    uses: o/formal@{commit}\n");
    assert_eq!(pin(&named("main"), None), of(&named("new")));
    let other = "  # - uses: o/formal@main\n  - uses: o/formal-x@main\n";
    assert_eq!(pin(other, Some("2")), of(other));
}
