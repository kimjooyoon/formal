//! Cargo with the packages that a repository uses as they are in the folders next to it, also unpublished.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::{Result, cargo, ship, worktree};

/// The packages of the `Cargo.lock` here whose repository is next to this one. This tool isn't among them.
fn near() -> Result<Vec<PathBuf>> {
    let main = worktree::main_checkout()?;
    let around = main.parent().ok_or("no folder around this one")?;
    let packages = ship::sources(&fs::read_to_string("Cargo.lock")?).into_keys();
    let near = packages.filter(|name| name != ship::TOOL).map(|name| around.join(name));
    Ok(near.filter(|folder| folder.join("Cargo.toml").is_file()).collect())
}

/// Settings for Cargo that take the packages of this lock file from these folders.
fn settings(lock: &[u8], near: &[&PathBuf]) -> Result<Vec<String>> {
    let used = ship::sources(&String::from_utf8_lossy(lock));
    let mut settings = Vec::new();
    for near in near {
        let name = ship::package(near)?;
        if let Some((address, _)) = used.get(&name) {
            settings.push(format!("patch.{address:?}.{name}.path={:?}", near.display().to_string()));
        }
    }
    Ok(settings)
}

/// Settings for rust-analyzer that do the same with those of these folders that a repository uses, and the state of the
/// code that it sees then.
pub fn seen(folder: &Path, near: &[PathBuf]) -> Result<(String, String)> {
    let lock = fs::read(folder.join("Cargo.lock"))?;
    let (mut args, mut state) = (Vec::new(), ship::own_code(folder)?);
    for near in near {
        for setting in settings(&lock, &[near])? {
            args.extend(["--config".to_string(), setting]);
            state += &ship::own_code(near)?;
        }
    }
    Ok((json!({"cargo": {"extraArgs": args, "metadataExtraArgs": args}}).to_string(), state))
}

/// The same for this repository and all its neighbours.
pub fn all() -> Result<Vec<String>> {
    settings(&fs::read("Cargo.lock")?, &near()?.iter().collect::<Vec<_>>())
}

/// Does this with such settings, and leaves `Cargo.lock` as it was.
fn with<T>(folder: &Path, near: &[&PathBuf], work: impl FnOnce(&[String]) -> Result<T>) -> Result<T> {
    let lock = folder.join("Cargo.lock");
    let before = fs::read(&lock)?;
    let settings = settings(&before, near)?;
    let done = work(&settings);
    fs::write(&lock, before)?;
    done
}

/// Runs Cargo here with all neighbours.
pub fn local(args: &[&str]) -> Result<String> {
    let near = near()?;
    let done =
        with(Path::new("."), &near.iter().collect::<Vec<_>>(), |settings| ship::cargo(Path::new("."), settings, args))?;
    let names = near.iter().map(|folder| ship::package(folder)).collect::<Result<Vec<_>>>()?;
    Ok(format!("ok: {done}, with {}", names.join(" ")))
}

/// What Cargo prints here with all neighbours, or as it is in another folder, if it succeeds.
pub fn said(folder: Option<&Path>, args: &[&str]) -> Result<String> {
    let near = if folder.is_some() { Vec::new() } else { near()? };
    let folder = folder.unwrap_or(Path::new("."));
    with(folder, &near.iter().collect::<Vec<_>>(), |settings| {
        let done = cargo(folder, settings, args).output()?;
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        if done.status.success() {
            return Ok(said);
        }
        let all = said + &String::from_utf8_lossy(&done.stderr);
        let wrong = all.lines().filter(|line| ["error", "panicked", "FAILED"].iter().any(|word| line.contains(word)));
        Err(wrong.take(10).collect::<Vec<_>>().join("\n").into())
    })
}

/// Tests a repository with those of these that it uses.
pub fn test(folder: &Path, near: &[&PathBuf]) -> Result<String> {
    with(folder, near, |settings| ship::test(folder, settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;

    /// What is known of code goes out of date when a repository that it uses changes, and not with any other.
    #[test]
    fn the_code_that_is_seen_is_that_of_the_neighbours() {
        let around = std::env::temp_dir().join(format!("formal-near-{}", std::process::id()));
        _ = fs::remove_dir_all(&around);
        let [upper, lower, other] = ["upper", "lower", "other"].map(|name| around.join(name));
        for folder in [&upper, &lower, &other] {
            fs::create_dir_all(folder).unwrap();
            git(folder, &["init", "-q"]).unwrap();
            let address = format!("https://x/{}", folder.file_name().unwrap().display());
            git(folder, &["remote", "add", "origin", &address]).unwrap();
        }
        let lock = "[[package]]\nname = \"lower\"\nsource = \"git+https://x/lower#1\"\n";
        fs::write(upper.join("Cargo.lock"), lock).unwrap();
        let seen = || seen(&upper, &[lower.clone(), other.clone()]).unwrap();
        let (settings, before) = seen();
        let path = format!("patch.\\\"https://x/lower\\\".lower.path=\\\"{}\\\"", lower.display());
        assert!(settings.contains(&path) && !settings.contains("other"), "{settings}");
        fs::write(other.join("a.rs"), "new").unwrap();
        assert_eq!(seen().1, before);
        fs::write(lower.join("a.rs"), "new").unwrap();
        assert!(seen().1 != before);
        fs::remove_dir_all(around).unwrap();
    }
}
