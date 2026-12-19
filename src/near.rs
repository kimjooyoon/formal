//! Cargo with the packages that a repository uses as they are in the folders next to it, also unpublished.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, output, ship};

/// The packages of the `Cargo.lock` here whose repository is next to this one. This tool isn't among them.
fn near() -> Result<Vec<PathBuf>> {
    let mut git = Command::new("git");
    let shared = output(git.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?;
    // (in a worktree too, this is the folder of the main checkout)
    let around = Path::new(&shared).parent().and_then(Path::parent).ok_or("no folder around this one")?;
    let packages = ship::sources(&fs::read_to_string("Cargo.lock")?).into_keys();
    let near = packages.filter(|name| name != env!("CARGO_PKG_NAME")).map(|name| around.join(name));
    Ok(near.filter(|folder| folder.join("Cargo.toml").is_file()).collect())
}

/// Does this with settings for Cargo that take packages from these folders, and leaves `Cargo.lock` as it was.
fn with<T>(folder: &Path, near: &[&PathBuf], work: impl FnOnce(&[String]) -> Result<T>) -> Result<T> {
    let lock = folder.join("Cargo.lock");
    let before = fs::read(&lock)?;
    let used = ship::sources(&String::from_utf8_lossy(&before));
    let mut settings = Vec::new();
    for near in near {
        let name = ship::package(near)?;
        if let Some((address, _)) = used.get(&name) {
            settings.push(format!("patch.{address:?}.{name}.path={:?}", near.display().to_string()));
        }
    }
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

/// Tests a repository with those of these that it uses.
pub fn test(folder: &Path, near: &[&PathBuf]) -> Result<String> {
    with(folder, near, |settings| ship::test(folder, settings))
}
