use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Result, rules, setup};

fn list() -> Result<PathBuf> {
    Ok(setup::cache()?.join("builds"))
}

pub fn known() -> Result<Vec<PathBuf>> {
    let list = fs::read_to_string(list()?).unwrap_or_default();
    Ok(list.lines().map(PathBuf::from).filter(|folder| folder.exists()).collect())
}

pub fn manage(folder: &Path) -> Result<()> {
    let folder = folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))?;
    if !folder.join("Cargo.toml").exists() {
        return Err(format!("{}: no Cargo project", folder.display()).into());
    }
    if !known()?.contains(&folder) {
        fs::create_dir_all(setup::cache()?)?;
        let line = format!("{}\n", folder.display());
        File::options().append(true).create(true).open(list()?)?.write_all(line.as_bytes())?;
    }
    Ok(())
}

pub fn clean() -> Result<Vec<String>> {
    let mut said = Vec::new();
    for target in known()?.into_iter().map(|folder| folder.join("target")) {
        let mib = size(&target) >> 20;
        if mib > rules::MAX_TARGET_MIB {
            said.push(match delete(&target) {
                Ok(()) => format!("deleted {} ({mib} MiB)", target.display()),
                Err(why) => format!("kept {} ({mib} MiB): {why}", target.display()),
            });
        }
    }
    Ok(said)
}

fn delete(target: &Path) -> Result<()> {
    if target.is_symlink() || !fs::read_to_string(target.join("CACHEDIR.TAG")).is_ok_and(|tag| tag.contains("cargo")) {
        return Err("Cargo didn't make it".into());
    }
    let mut held = Vec::new();
    for path in locks(target, 2)? {
        let lock = File::open(path)?;
        lock.try_lock().map_err(|_| "a build is using it")?;
        held.push(lock);
    }
    Ok(fs::remove_dir_all(target)?)
}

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

fn size(folder: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(folder) else { return 0 };
    let about = entries.flatten().filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)));
    about.map(|(path, about)| if about.is_dir() { size(&path) } else { about.len() }).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_idle_folders_of_cargo_are_deleted() {
        let target = crate::tests::folder("target");
        let profile = target.join("triple/debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("big"), [0; 1000]).unwrap();
        assert_eq!(size(&target), 1000);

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
