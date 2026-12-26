use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, Scratch, cargo, digest, output, ship, worktree, write};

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

fn artifacts(stdout: &[u8], folder: &Path, target: &Path, build: &Path) -> Result<(String, Value)> {
    let mut tests = Vec::new();
    let mut offset = 0;
    for line in stdout.split_inclusive(|b| *b == b'\n') {
        offset += line.len();
        let Ok(event) = serde_json::from_slice::<Value>(line) else { continue };
        if event["reason"] == "build-finished" {
            if event["success"] != true || tests.is_empty() {
                break;
            }
            let origin = json!({"target":digest(target),"intermediate":digest(build),"tests":tests});
            return Ok((String::from_utf8_lossy(&stdout[offset..]).into_owned(), origin));
        }
        if event["reason"] != "compiler-artifact" || event["profile"]["test"] != true {
            continue;
        }
        let Some(path) = event["executable"].as_str() else { continue };
        let file = Path::new(path).canonicalize()?;
        let src = Path::new(event["target"]["src_path"].as_str().ok_or(fault!("measure_source"))?).canonicalize()?;
        let src = src.strip_prefix(folder).map_err(|_| fault!("measure_source"))?;
        let exe = file.strip_prefix(build).map_err(|_| fault!("measure_executable"))?;
        if !file.is_file() || src.starts_with("target/measured") {
            return Err(fault!("measure_executable"));
        }
        tests.push(json!({"source":src,"executable":exe}));
    }
    Err(fault!("measure_artifacts"))
}

pub fn said(folder: Option<&Path>, args: &[&str], first: bool) -> Result<(String, Value)> {
    let near = if folder.is_some() { Vec::new() } else { near()? };
    let root = folder.unwrap_or(Path::new(".")).canonicalize()?;
    let folder = root.as_path();
    let pair = folder.join("target/measure-pair");
    let target = pair.join("output");
    let build = pair.join("intermediate");
    for dir in [&target, &build] {
        fs::create_dir_all(dir)?;
        if dir.canonicalize()? != *dir {
            return Err(fault!("measure_path"));
        }
    }
    with(folder, &near, |settings| {
        let isolated = |args: &[&str]| {
            let mut command = cargo(folder, settings, args);
            command
                .env("CARGO_TARGET_DIR", &target)
                .env("CARGO_BUILD_TARGET_DIR", &target)
                .env("CARGO_BUILD_BUILD_DIR", &build);
            command
        };
        if first {
            let mut meta = isolated(&["metadata", "--format-version=1", "--no-deps"]);
            let dirs: Value = serde_json::from_str(&output(&mut meta)?)?;
            if dirs["target_directory"].as_str() != target.to_str()
                || dirs["build_directory"].as_str() != build.to_str()
            {
                return Err(fault!("measure_path"));
            }
        }
        let mut command = isolated(args);
        let _scratch = Scratch::new(folder, std::process::id(), &mut command)?;
        let done = command.output()?;
        if done.status.success() {
            return artifacts(&done.stdout, folder, &target, &build);
        }
        let all = String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr);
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
    fn measurement_needs_a_local_test_artifact() {
        let folder = Path::new(".").canonicalize().unwrap();
        let test = std::env::current_exe().unwrap().canonicalize().unwrap();
        let build = test.parent().unwrap();
        let event = json!({"reason":"compiler-artifact","profile":{"test":true},
            "target":{"src_path":folder.join("src/near.rs")},"executable":test});
        let end = json!({"reason":"build-finished","success":true});
        let data = format!("{event}\n{end}\nmeasured n 1 ops\n");
        let read = |data: &str, dir: &Path| artifacts(data.as_bytes(), &folder, &folder, dir);
        assert!(read(&end.to_string(), build).unwrap_err().is("measure_artifacts"));
        assert!(read(&data, &folder.join("src")).unwrap_err().is("measure_executable"));
        assert_eq!(read(&data, build).unwrap().0, "measured n 1 ops\n");
    }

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
