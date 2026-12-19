//! `worktree`: one folder and one branch for each piece of work.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, git, output, rules, setup};

/// The main checkout, also when this runs in a worktree.
pub fn main_checkout() -> Result<PathBuf> {
    let git = git(Path::new("."), &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    Ok(PathBuf::from(git).parent().ok_or("no main checkout")?.to_path_buf())
}

/// The folder and the branch of each worktree but the main checkout.
fn worktrees() -> Result<Vec<(String, String)>> {
    let listing = git(Path::new("."), &["worktree", "list", "--porcelain"])?;
    let entries = listing.split("\n\n").skip(1).map(|entry| {
        let field = |name| entry.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("(detached)").to_string();
        (field("worktree "), field("branch refs/heads/"))
    });
    Ok(entries.collect())
}

/// Can this be the name of a branch, a folder and a package?
pub fn check_name(name: &str) -> Result<()> {
    let is_fine = |byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-');
    if name.is_empty() || name.starts_with('-') || !name.bytes().all(is_fine) {
        return Err(format!("{name}: use lowercase letters, digits and dashes").into());
    }
    Ok(())
}

pub fn new(name: &str) -> Result<String> {
    check_name(name)?;
    let open = worktrees()?.len() as u64;
    if open >= rules::MAX_WORKTREES {
        return Err(
            format!("{open} worktrees are open, the most allowed\nnext: cargo formal worktree remove NAME").into()
        );
    }
    let root = main_checkout()?;
    let folder = root.join(rules::WORKTREE_FOLDER).join(name);
    let branch = format!("{}{name}", rules::BRANCH_PREFIX);
    // Start from what is on GitHub, or from the local branch without a network.
    let fetched = git(Path::new("."), &["fetch", "-q", "origin", rules::BASE_BRANCH]).is_ok();
    let base = if fetched { format!("origin/{}", rules::BASE_BRANCH) } else { rules::BASE_BRANCH.to_string() };
    output(Command::new("git").args(["worktree", "add", "-q", "--no-track", "-b", &branch]).arg(&folder).arg(&base))?;
    setup::link(&folder)?;
    Ok(format!("cd {}", folder.display()))
}

pub fn list() -> Result<String> {
    let show = |(folder, branch): (String, String)| format!("{branch} {folder}");
    Ok(worktrees()?.into_iter().map(show).collect::<Vec<_>>().join("\n"))
}

pub fn remove(name: &str) -> Result<String> {
    let root = main_checkout()?;
    let folder = root.join(rules::WORKTREE_FOLDER).join(name);
    let branch = format!("{}{name}", rules::BRANCH_PREFIX);
    if !worktrees()?.iter().any(|(_, open)| *open == branch) {
        return Err(format!("no worktree {name}\nnext: cargo formal worktree list").into());
    }
    // Without --force, git refuses to delete uncommitted work.
    output(Command::new("git").arg("-C").arg(&root).args(["worktree", "remove"]).arg(&folder))?;
    let merged = git(&root, &["branch", "-d", &branch]).is_ok();
    Ok(if merged { "ok".into() } else { format!("ok, and kept {branch}, which isn't merged") })
}
