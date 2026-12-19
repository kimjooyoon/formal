//! `setup` and `clean`: the proof checker, and the space that it takes.
//!
//! One folder for each Rattle commit, in the user's cache, holds AnTT's executable
//! and its libraries. `.tools` in each repository and worktree links to it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, builds, output, rules, run};

pub const ANTT: &str = ".tools/antt";

/// What this tool keeps for the user, outside the repositories.
pub fn cache() -> Result<PathBuf> {
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(cache) => PathBuf::from(cache),
        None => Path::new(&std::env::var_os("HOME").ok_or("no HOME")?).join(".cache"),
    };
    Ok(cache.join("formal"))
}

/// The folder of the proof checker that this version of the tool wants.
fn home() -> Result<PathBuf> {
    Ok(cache()?.join(rules::RATTLE_COMMIT))
}

/// Links `.tools` in this repository or worktree to the proof checker.
pub fn link(folder: &Path) -> Result<()> {
    let (link, home) = (folder.join(".tools"), home()?);
    if fs::read_link(&link).is_ok_and(|target| target == home) {
        return Ok(());
    }
    if link.is_symlink() {
        fs::remove_file(&link)?;
    }
    Ok(std::os::unix::fs::symlink(home, link)?)
}

/// Is the proof checker there? If it is, `.tools` leads to it.
pub fn installed() -> Result<()> {
    if !home()?.join("antt").exists() {
        return Err("the proof checker isn't installed\nnext: cargo formal setup".into());
    }
    link(Path::new("."))
}

pub fn setup() -> Result<()> {
    if installed().is_ok() {
        println!("ok: the proof checker is ready");
        return Ok(());
    }
    let (free, memory) = (free_mib()?, memory_mib()?);
    if free < rules::MIN_FREE_MIB {
        return Err(format!("{free} MiB of disk are free, and {} are needed", rules::MIN_FREE_MIB).into());
    }
    if memory < rules::MIN_MEMORY_MIB {
        return Err(format!("{memory} MiB of memory, and {} are needed", rules::MIN_MEMORY_MIB).into());
    }
    let home = home()?;
    let rattle = home.join("rattle");
    if rattle.exists() {
        fs::remove_dir_all(&rattle)?;
    }
    fs::create_dir_all(&rattle)?;
    let git = |args: &[&str]| run(Command::new("git").arg("-C").arg(&rattle).args(args));
    git(&["init", "-q"])?;
    // Mathlib is most of AnTT's folder, and we don't use it.
    git(&["sparse-checkout", "set", "--no-cone", "/antt/", "!/antt/mathlib/"])?;
    git(&["remote", "add", "origin", "https://github.com/anthropics/rattle"])?;
    git(&["fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", rules::RATTLE_COMMIT])?;
    git(&["checkout", "-q", "FETCH_HEAD"])?;

    let source = rattle.join("antt");
    let pinned = fs::read_to_string(source.join("rust-toolchain.toml"))?;
    let toolchain = pinned
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .ok_or("no channel in rust-toolchain.toml")?;
    run(Command::new("rustup").args(["toolchain", "install", toolchain, "--profile", "minimal"]))?;
    run(Command::new("rustup")
        .args(["run", toolchain, "cargo", "build", "--release", "-p", "antt"])
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(&source))?;
    // Under its own name only once it is whole, so that a setup cut short isn't taken for done.
    fs::copy(source.join("target/release/antt"), home.join("antt.new"))?;
    fs::rename(home.join("antt.new"), home.join("antt"))?;
    link(Path::new("."))?;
    clean()
}

/// Deletes large builds, and what only a rebuild of the proof checker would use.
pub fn clean() -> Result<()> {
    builds::clean()?;
    if installed().is_ok() {
        for leftover in ["antt/target", ".git"] {
            let leftover = home()?.join("rattle").join(leftover);
            if leftover.exists() {
                fs::remove_dir_all(leftover)?;
            }
        }
    }
    run(Command::new("git").args(["worktree", "prune"]))?;
    println!("ok: {} MiB are free", free_mib()?);
    Ok(())
}

pub fn free_mib() -> Result<u64> {
    let table = output(Command::new("df").args(["-Pm", "."]))?;
    let free = table.lines().last().and_then(|line| line.split_whitespace().nth(3)).ok_or("df: no answer")?;
    Ok(free.parse()?)
}

fn memory_mib() -> Result<u64> {
    if let Ok(table) = fs::read_to_string("/proc/meminfo") {
        let total = table.split_whitespace().nth(1).ok_or("/proc/meminfo: no total")?;
        return Ok(total.parse::<u64>()? / 1024);
    }
    Ok(output(Command::new("sysctl").args(["-n", "hw.memsize"]))?.parse::<u64>()? / 1024 / 1024)
}
