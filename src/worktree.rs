//! `worktree`: one folder and one branch for each piece of work.

use std::path::PathBuf;
use std::process::Command;

use crate::{Result, output, rules, run, setup};

/// The main checkout, also when this runs in a worktree.
fn main_checkout() -> Result<PathBuf> {
    let git = output(Command::new("git").args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?;
    Ok(PathBuf::from(git).parent().ok_or("no main checkout")?.to_path_buf())
}

/// The folder and the branch of each worktree but the main checkout.
fn worktrees() -> Result<Vec<(String, String)>> {
    let listing = output(Command::new("git").args(["worktree", "list", "--porcelain"]))?;
    let entries = listing.split("\n\n").skip(1).map(|entry| {
        let field = |name| entry.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("(detached)").to_string();
        (field("worktree "), field("branch refs/heads/"))
    });
    Ok(entries.collect())
}

pub fn new(name: &str) -> Result<()> {
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || name.starts_with('-')
    {
        return Err(format!("{name}: use lowercase letters, digits and dashes").into());
    }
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
    let fetched = output(Command::new("git").args(["fetch", "-q", "origin", rules::BASE_BRANCH])).is_ok();
    let base = if fetched { format!("origin/{}", rules::BASE_BRANCH) } else { rules::BASE_BRANCH.to_string() };
    output(Command::new("git").args(["worktree", "add", "-q", "--no-track", "-b", &branch]).arg(&folder).arg(&base))?;
    setup::link(&folder)?;
    println!("ok: branch {branch} from {base}\nnext: cd {}", folder.display());
    Ok(())
}

pub fn list() -> Result<()> {
    let worktrees = worktrees()?;
    println!("worktrees: {} of {}", worktrees.len(), rules::MAX_WORKTREES);
    for (folder, branch) in worktrees {
        let stray = if branch.starts_with(rules::BRANCH_PREFIX) { "" } else { " (not made by this tool)" };
        println!("  {branch}  {folder}{stray}");
    }
    Ok(())
}

pub fn remove(name: &str) -> Result<()> {
    let root = main_checkout()?;
    let folder = root.join(rules::WORKTREE_FOLDER).join(name);
    let branch = format!("{}{name}", rules::BRANCH_PREFIX);
    if !worktrees()?.iter().any(|(_, open)| *open == branch) {
        return Err(format!("no worktree {name}\nnext: cargo formal worktree list").into());
    }
    // Without --force, git refuses to delete uncommitted work.
    run(Command::new("git").arg("-C").arg(&root).args(["worktree", "remove"]).arg(&folder))?;
    match output(Command::new("git").arg("-C").arg(&root).args(["branch", "-d", &branch])) {
        Ok(_) => println!("ok: removed the worktree and its merged branch"),
        Err(_) => println!("ok: removed the worktree; kept {branch}, which isn't merged"),
    }
    Ok(())
}
