use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, Scratch, cargo, ship, worktree, write};

pub fn near() -> Result<Vec<PathBuf>> {
    let main = worktree::main_checkout()?;
    let around = main.parent().ok_or(fault!("no_folder"))?;
    let packages = ship::sources(&fs::read_to_string("Cargo.lock")?).into_keys();
    let near = packages.filter(|name| name != ship::TOOL).map(|name| around.join(name));
    Ok(near.filter(|folder| folder.join("Cargo.toml").is_file()).collect())
}

const PATCH: &str = "patch.";

pub fn is_patched(settings: &[String]) -> bool {
    settings.iter().any(|setting| setting.starts_with(PATCH))
}

fn patch(folder: &Path, name: &str, address: &str) -> String {
    format!("{PATCH}{address:?}.{name}.path={:?}", folder.display().to_string())
}

fn settings(lock: &[u8], near: &[PathBuf]) -> Result<Vec<String>> {
    let used = ship::sources(&String::from_utf8_lossy(lock));
    let mut settings = Vec::new();
    for near in near {
        let name = ship::package(near)?;
        if let Some((address, _)) = used.get(&name) {
            settings.push(patch(near, &name, address));
        }
    }
    Ok(settings)
}

pub type Sources = BTreeMap<PathBuf, (String, String)>;

pub fn sources(folders: &[PathBuf]) -> Result<Sources> {
    let source = |folder: &PathBuf| Ok((folder.clone(), (ship::package(folder)?, ship::own_code(folder)?)));
    Ok(ship::side_by_side(folders.iter().map(|folder| || source(folder)).collect())?.into_iter().collect())
}

pub fn seen(folder: &Path, near: &Sources) -> Result<(String, String)> {
    let used = ship::sources(&fs::read_to_string(folder.join("Cargo.lock"))?);
    let mut args = Vec::new();
    let mut state = near[folder].1.clone();
    for (path, (name, code)) in near {
        if let Some((address, _)) = used.get(name) {
            args.extend(["--config".to_string(), patch(path, name, address)]);
            state += code;
        }
    }
    Ok((json!({"cargo": {"extraArgs": args, "metadataExtraArgs": args}}).to_string(), state))
}

pub fn all() -> Result<Vec<String>> {
    settings(&fs::read("Cargo.lock")?, &near()?)
}

// Cargo gets a lock file of its own, so nobody sees that of the folder change.
fn with<T>(folder: &Path, near: &[PathBuf], work: impl FnOnce(&[String]) -> Result<T>) -> Result<T> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let before = fs::read(folder.join("Cargo.lock"))?;
    let own = format!("target/lock-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
    let own = std::path::absolute(folder)?.join(own);
    let lock = own.join("Cargo.lock");
    write(&lock, &before)?;
    let mut settings = settings(&before, near)?;
    settings.push(format!("resolver.lockfile-path={:?}", lock.display().to_string()));
    let done = work(&settings);
    fs::remove_dir_all(own)?;
    done
}

pub fn local(args: &[&str]) -> Result<Value> {
    let near = near()?;
    let done = with(Path::new("."), &near, |settings| ship::cargo(Path::new("."), settings, args))?;
    let names = near.iter().map(|folder| ship::package(folder)).collect::<Result<Vec<_>>>()?;
    Ok(json!({"ok":true,"ran":[done],"with":names}))
}

pub fn said(folder: Option<&Path>, args: &[&str]) -> Result<String> {
    let near = if folder.is_some() { Vec::new() } else { near()? };
    let folder = folder.unwrap_or(Path::new("."));
    with(folder, &near, |settings| {
        let mut command = cargo(folder, settings, args);
        let _scratch = Scratch::new(folder, std::process::id(), &mut command)?;
        let done = command.output()?;
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        if done.status.success() {
            return Ok(said);
        }
        let all = said + &String::from_utf8_lossy(&done.stderr);
        let wrong = all.lines().filter(|line| ["error", "panicked", "FAILED"].iter().any(|word| line.contains(word)));
        Err(fault!("cargo", "argv": args, "folder": folder, "said": wrong.take(10).collect::<Vec<_>>().join("\n")))
    })
}

pub fn test(folder: &Path, near: &[PathBuf]) -> Result<Value> {
    with(folder, near, |settings| ship::test(folder, settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;

    #[test]
    fn the_code_that_is_seen_is_that_of_the_neighbours() {
        let around = crate::tests::folder("near");
        let [upper, lower, other] = ["upper", "lower", "other"].map(|name| around.join(name));
        for folder in [&upper, &lower, &other] {
            fs::create_dir_all(folder).unwrap();
            git(folder, &["init", "-q"]).unwrap();
            let address = format!("https://x/{}", folder.file_name().unwrap().display());
            git(folder, &["remote", "add", "origin", &address]).unwrap();
        }
        let lock = "[[package]]\nname = \"lower\"\nsource = \"git+https://x/lower#1\"\n";
        fs::write(upper.join("Cargo.lock"), lock).unwrap();
        let seen = || seen(&upper, &sources(&[upper.clone(), lower.clone(), other.clone()]).unwrap()).unwrap();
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
