use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, git, output, remote, rules, setup, ship};

pub fn main_checkout() -> Result<PathBuf> {
    let git = git(Path::new("."), &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    Ok(PathBuf::from(git).parent().ok_or(fault!("no_main_checkout"))?.to_path_buf())
}

fn worktrees() -> Result<Vec<(String, String)>> {
    let listing = git(Path::new("."), &["worktree", "list", "--porcelain"])?;
    let entries = listing.split("\n\n").skip(1).map(|entry| {
        let field = |name| entry.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("(detached)").to_string();
        (field("worktree "), field("branch refs/heads/"))
    });
    Ok(entries.collect())
}

pub fn check_name(name: &str) -> Result<()> {
    let is_fine = |byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-');
    if name.is_empty() || name.starts_with('-') || !name.bytes().all(is_fine) {
        return Err(fault!("bad_name", "name": name, "allowed": "a-z0-9-"));
    }
    Ok(())
}

pub fn new(name: &str) -> Result<Value> {
    check_name(name)?;
    let open = worktrees()?.len() as u64;
    if open >= rules::MAX_WORKTREES {
        return Err(fault!("too_many_worktrees", "open": open, "most": rules::MAX_WORKTREES)
            .next(&["worktree", "remove", "NAME"]));
    }
    let root = main_checkout()?;
    let folder = root.join(rules::WORKTREE_FOLDER).join(name);
    let branch = format!("{}{name}", rules::BRANCH_PREFIX);
    let fetched = ship::with_origin(Path::new("."), &["fetch", "-q", "origin", rules::BASE_BRANCH]).is_ok();
    let base = if fetched { format!("origin/{}", rules::BASE_BRANCH) } else { rules::BASE_BRANCH.to_string() };
    output(Command::new("git").args(["worktree", "add", "-q", "--no-track", "-b", &branch]).arg(&folder).arg(&base))?;
    setup::link(&folder)?;
    Ok(json!({"folder":folder,"branch":branch}))
}

pub fn list() -> Result<Value> {
    let row = |(folder, branch): (String, String)| json!({"folder":folder,"branch":branch});
    Ok(worktrees()?.into_iter().map(row).collect())
}

pub fn remove(name: &str) -> Result<Value> {
    let root = main_checkout()?;
    let folder = root.join(rules::WORKTREE_FOLDER).join(name);
    let branch = format!("{}{name}", rules::BRANCH_PREFIX);
    if !worktrees()?.iter().any(|(_, open)| *open == branch) {
        return Err(fault!("no_worktree", "name": name).next(&["worktree", "list"]));
    }
    output(Command::new("git").arg("-C").arg(&root).args(["worktree", "remove"]).arg(&folder))?;
    let known = git(&root, &["rev-parse", &branch])?;
    let merged = git(&root, &["branch", "-d", &branch]).is_ok();
    let mut said = json!({"removed":folder,"branch":branch,"here":if merged { "deleted" } else { "kept_unmerged" }});
    match remote::forget(&root, &branch, &known) {
        Ok(true) => said["origin"] = "deleted".into(),
        Ok(false) => {}
        Err(error) => {
            said["origin"] = "kept".into();
            said["why"] = error.said;
        }
    }
    Ok(said)
}
