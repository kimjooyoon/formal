use std::collections::BTreeSet;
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

// The workflow without what a new pin changes. The sum of anything else stays.
pub fn unpinned(text: &str) -> String {
    pinned(text, "uses: kimjooyoon/formal@", "", &mut || None)
}

// What the workflow names behind the @ of the action.
pub fn pins(text: &str) -> BTreeSet<String> {
    let of = |line: &str| Some(line.split_once("uses: kimjooyoon/formal@")?.1.trim().to_string());
    text.lines().filter_map(of).collect()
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
        let column = " ".repeat(before.len());
        let is_with = lines.next_if(|line| line.trim() == "with:").is_some();
        let known = lines.next_if(|line| is_with && line.trim().starts_with("sha256: "));
        let known = known.and_then(|line| line.trim().strip_prefix("sha256: "));
        // What stands there may be the sum of another tool, so it stays only where nobody can say it any more.
        let sum = sum().or_else(|| known.filter(|_| of == commit).map(str::to_string));
        // What else the action is told stays.
        let has_more = is_with && lines.peek().is_some_and(|line| line.starts_with(&format!("{column}  ")));
        if sum.is_some() || has_more {
            done += &format!("{column}with:\n");
        }
        if let Some(sum) = sum {
            done += &format!("{column}  sha256: {sum}\n");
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
    assert_eq!(pin(&known("new", "1"), Some("2")), of(&known("new", "2")), "a sum of another tool is put right");
    let named = |commit: &str| format!("  - name: x\n    uses: o/formal@{commit}\n");
    assert_eq!(pin(&named("main"), None), of(&named("new")));
    let more = "      run: true\n      cache: x\n";
    let told = |with: &str| format!("  - uses: o/formal@{with}{more}");
    let with = told("new\n    with:\n      sha256: 2\n");
    assert_eq!(pin(&told("old\n    with:\n"), Some("2")), of(&with));
    assert_eq!(pin(&told("old\n    with:\n      sha256: 1\n"), Some("2")), of(&with));
    assert_eq!(pin(&told("old\n    with:\n      sha256: 1\n"), None), of(&told("new\n    with:\n")));
    let other = "  # - uses: o/formal@main\n  - uses: o/formal-x@main\n";
    assert_eq!(pin(other, Some("2")), of(other));
}

#[test]
fn only_a_pin_is_left_out() {
    let of = |commit: &str, sum: &str, other: &str, more: &str| {
        format!(
            "  - uses: kimjooyoon/formal@{commit}\n    with:\n      sha256: {sum}\n{more}  - uses: a/b@c\n    with:\n      sha256: {other}\n"
        )
    };
    let more = "      run: true\n";
    assert_eq!(unpinned(&of("old", "1", "1", more)), unpinned(&of("new", "2", "1", more)));
    assert_ne!(unpinned(&of("old", "1", "1", more)), unpinned(&of("old", "1", "2", more)));
    assert_ne!(unpinned(&of("old", "1", "1", more)), unpinned(&of("old", "1", "1", "")));
}
