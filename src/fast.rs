use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use crate::{Result, digest};

const SETUP: [&str; 5] = ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml", "tools/Cargo.toml"];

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
        if std::env::var_os("CARGO_TARGET_DIR").is_some() || !build.status()?.success() {
            return Err(Command::new("cargo").arg(name).args(args).exec().into());
        }
        if let Some(state) = state(root, &program, start) {
            fs::write(&known, state)?;
        }
    }
    Err(Command::new(program).args(first).args(args).exec().into())
}

fn state(root: &Path, program: &Path, start: SystemTime) -> Option<String> {
    let mut seen = Vec::new();
    let built_from = fs::read_to_string(program.with_extension("d")).ok()?;
    let code = built_from.lines().next()?.split_once(": ").map_or("", |(_, files)| files);
    let code = code.replace("\\ ", "\0");
    let files = code.split(' ').filter(|file| !file.is_empty()).map(|file| root.join(file.replace('\0', " ")));
    for file in files.chain(SETUP.map(|file| root.join(file))) {
        match fs::metadata(&file) {
            Ok(about) if about.modified().ok()? > start => return None,
            Ok(about) => seen.push((file, Some((about.len(), about.modified().ok()?)))),
            Err(_) => seen.push((file, None)),
        }
    }
    let about = fs::metadata(program).ok()?;
    Some(digest((seen, about.len(), about.modified().ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn every_change_is_seen() -> Result<()> {
        let root = crate::tests::folder("fast with spaces");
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
        fs::write(&code, "code")?;
        assert_eq!(state(&root, &program, SystemTime::now() - Duration::from_secs(9)), None);
        Ok(fs::remove_dir_all(root)?)
    }
}
