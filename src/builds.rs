//! `clean`: what builds leave on the disk.
//!
//! Every repository and worktree in which this tool runs is on a list in the user's
//! cache. `clean FOLDER` puts any other Cargo project on it, so one command, from
//! anywhere, manages them all. A `target` folder above the limit is deleted, and
//! Cargo makes it again when it is needed.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{Result, rules, setup};

fn list() -> Result<PathBuf> {
    Ok(setup::cache()?.join("builds"))
}

/// The folders on the list that are still there.
pub fn known() -> Result<Vec<PathBuf>> {
    let list = fs::read_to_string(list()?).unwrap_or_default();
    Ok(list.lines().map(PathBuf::from).filter(|folder| folder.exists()).collect())
}

/// Puts a folder on the list.
pub fn manage(folder: &Path) -> Result<()> {
    let folder = folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))?;
    if !folder.join("Cargo.toml").exists() {
        return Err(format!("{}: no Cargo project", folder.display()).into());
    }
    if !known()?.contains(&folder) {
        fs::create_dir_all(setup::cache()?)?;
        writeln!(File::options().append(true).create(true).open(list()?)?, "{}", folder.display())?;
    }
    Ok(())
}

/// The builds above the limit, with their sizes in MiB.
pub fn too_large() -> Result<Vec<(PathBuf, u64)>> {
    let builds = known()?.into_iter().map(|folder| folder.join("target")).filter(|target| target.exists());
    let sizes = builds.map(|target| Ok((size(&target)? >> 20, target)));
    let sizes = sizes.collect::<Result<Vec<_>>>()?.into_iter();
    Ok(sizes.filter(|(mib, _)| *mib > rules::MAX_TARGET_MIB).map(|(mib, target)| (target, mib)).collect())
}

pub fn clean() -> Result<Vec<Value>> {
    let delete = |(target, mib): (PathBuf, u64)| {
        let kept = delete(&target).err().map(|why| why.to_string());
        json!({"folder": target.display().to_string(), "mib": mib, "kept": kept})
    };
    Ok(too_large()?.into_iter().map(delete).collect())
}

/// Deletes a folder if Cargo made it and isn't using it.
fn delete(target: &Path) -> Result<()> {
    if target.is_symlink() || !fs::read_to_string(target.join("CACHEDIR.TAG")).is_ok_and(|tag| tag.contains("cargo")) {
        return Err("Cargo didn't make it".into());
    }
    // Cargo holds a lock in each profile's folder while it builds. Held here until all is gone.
    let mut held = Vec::new();
    for path in locks(target, 2)? {
        let lock = File::open(path)?;
        lock.try_lock().map_err(|_| "a build is using it")?;
        held.push(lock);
    }
    Ok(fs::remove_dir_all(target)?)
}

/// Cargo's lock files: in `target/PROFILE`, or `target/TRIPLE/PROFILE`.
fn locks(folder: &Path, depth: usize) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let (entry, depth_left) = (entry?, depth > 0);
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && depth_left {
            found.extend(locks(&entry.path(), depth - 1)?);
        } else if name.starts_with(".cargo") && name.ends_with("lock") {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// The bytes in a folder. What a running build deletes meanwhile counts as nothing.
fn size(folder: &Path) -> Result<u64> {
    let Ok(entries) = fs::read_dir(folder) else { return Ok(0) };
    let mut bytes = 0;
    for entry in entries.flatten() {
        let Ok(about) = entry.metadata() else { continue };
        bytes += if about.is_dir() { size(&entry.path())? } else { about.len() };
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_idle_folders_of_cargo_are_deleted() {
        let target = std::env::temp_dir().join(format!("formal-target-{}", std::process::id()));
        let profile = target.join("triple/debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("big"), [0; 1000]).unwrap();
        assert_eq!(size(&target).unwrap(), 1000);

        assert!(delete(&target).is_err(), "no tag");
        fs::write(target.join("CACHEDIR.TAG"), "created by cargo").unwrap();
        let lock = File::create(profile.join(".cargo-lock")).unwrap();
        lock.lock().unwrap();
        assert!(delete(&target).is_err(), "in use");
        assert!(profile.join("big").exists());

        let link = target.with_extension("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        lock.unlock().unwrap();
        assert!(delete(&link).is_err(), "leads elsewhere");
        fs::remove_file(&link).unwrap();

        delete(&target).unwrap();
        assert!(!target.exists());
    }
}
