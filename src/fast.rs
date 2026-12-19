//! Runs what `cargo NAME` runs, for the aliases of a repository, without the time that Cargo takes to find out that
//! there is nothing to build. That is most of a short call.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use crate::Result;

/// What Cargo looks at, but for the code.
const SETUP: [&str; 5] = ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml", "tools/Cargo.toml"];

/// Becomes the program of this alias. Returns only if there is no such alias, or if something is wrong.
pub fn run(name: &str, args: &[&str]) -> Result<()> {
    let here = std::env::current_dir()?;
    let Some(root) = here.ancestors().find(|folder| folder.join(".cargo/config.toml").is_file()) else { return Ok(()) };
    let config = fs::read_to_string(root.join(".cargo/config.toml"))?;
    let alias = |line: &str| line.strip_prefix(&format!("{name} = \""))?.strip_suffix('"').map(str::to_string);
    let Some(alias) = config.lines().find_map(alias) else { return Ok(()) };
    let words: Vec<&str> = alias.split(' ').collect();
    let ["run", "--quiet", "--release", "--package", package, "--", ref first @ ..] = words[..] else {
        return Err(Command::new("cargo").arg(name).args(args).exec().into());
    };
    let program = root.join("target/release").join(package);
    let known = program.with_extension("fast");
    let is_known = |state: &String| fs::read_to_string(&known).is_ok_and(|known| known == *state);
    if !state(root, &program, SystemTime::now()).as_ref().is_some_and(is_known) {
        let start = SystemTime::now();
        let mut build = Command::new("cargo");
        build.args(["build", "--quiet", "--release", "--package", package]).current_dir(root);
        // (a build that goes elsewhere is Cargo's to find)
        if std::env::var_os("CARGO_TARGET_DIR").is_some() || !build.status()?.success() {
            return Err(Command::new("cargo").arg(name).args(args).exec().into());
        }
        if let Some(state) = state(root, &program, start) {
            fs::write(&known, state)?;
        }
    }
    Err(Command::new(program).args(first).args(args).exec().into())
}

/// The sizes and times of the program and of all files that it was built from, if none changed after `start`.
fn state(root: &Path, program: &Path, start: SystemTime) -> Option<String> {
    let mut hasher = DefaultHasher::new();
    let built_from = fs::read_to_string(program.with_extension("d")).ok()?;
    let code = built_from.lines().next()?.split_once(": ").map_or("", |(_, files)| files);
    // (a name with a space is written with `\ `)
    let code = code.replace("\\ ", "\0");
    let files = code.split(' ').filter(|file| !file.is_empty()).map(|file| root.join(file.replace('\0', " ")));
    for file in files.chain(SETUP.map(|file| root.join(file))) {
        match fs::metadata(&file) {
            Ok(about) if about.modified().ok()? > start => return None,
            Ok(about) => (&file, about.len(), about.modified().ok()?).hash(&mut hasher),
            Err(_) => (&file, "none").hash(&mut hasher),
        }
    }
    let about = fs::metadata(program).ok()?;
    (about.len(), about.modified().ok()?).hash(&mut hasher);
    Some(format!("{:016x}", hasher.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn every_change_is_seen() -> Result<()> {
        let root = std::env::temp_dir().join(format!("fast {}", std::process::id()));
        fs::create_dir_all(root.join("tools"))?;
        let (program, code) = (root.join("program"), root.join("a b.rs"));
        fs::write(&program, "program")?;
        fs::write(&code, "code")?;
        fs::write(root.join("program.d"), format!("program: {}\n", code.display().to_string().replace(' ', "\\ ")))?;
        let later = || SystemTime::now() + Duration::from_secs(9);
        let mut states = vec![state(&root, &program, later())];
        assert!(states[0].is_some() && states[0] == state(&root, &program, later()));
        for file in ["a b.rs", "Cargo.lock", "Cargo.toml", "tools/Cargo.toml", "program"] {
            fs::write(root.join(file), format!("changed {file}"))?;
            let new = state(&root, &program, later());
            assert!(new.is_some() && !states.contains(&new), "{file}");
            states.push(new);
        }
        fs::remove_file(&code)?;
        assert!(!states.contains(&state(&root, &program, later())), "a file that is gone");
        // What changed while Cargo was building may not be in the program.
        fs::write(&code, "code")?;
        assert_eq!(state(&root, &program, SystemTime::now() - Duration::from_secs(9)), None);
        Ok(fs::remove_dir_all(root)?)
    }
}
