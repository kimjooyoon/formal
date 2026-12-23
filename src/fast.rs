use std::collections::BTreeSet;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use serde_json::Value;

use crate::{Result, digest};

const SETUP: [&str; 5] = ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml", "tools/Cargo.toml"];

pub fn run(name: &str, args: &[&str]) -> Result<()> {
    let here = std::env::current_dir()?;
    let Some(root) = here.ancestors().find(|folder| folder.join(".cargo/config.toml").is_file()) else { return Ok(()) };
    let config = fs::read_to_string(root.join(".cargo/config.toml"))?;
    let alias = |line: &str| line.strip_prefix(&format!("{name} = \""))?.strip_suffix('"').map(str::to_string);
    let Some(alias) = config.lines().find_map(alias) else { return Ok(()) };
    if ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(Command::new("cargo").arg(name).args(args).exec().into());
    }
    let words: Vec<&str> = alias.split(' ').collect();
    let Some(Run { profile, folder, package, first }) = recognised(&words) else {
        return Err(Command::new("cargo").arg(name).args(args).exec().into());
    };
    let folder = root.join("target").join(folder);
    // The name of the program, which need not be the package's, and what it was built from.
    let known = folder.join(package).with_extension("fast");
    let is_known = |kept: String| {
        let (built, kept) = kept.split_once('\n')?;
        let program = folder.join(built);
        (state(root, &program, SystemTime::now(), false)? == kept).then_some(program)
    };
    let program = match fs::read_to_string(&known).ok().and_then(is_known) {
        Some(program) => program,
        None => {
            let start = SystemTime::now();
            let mut build = Command::new("cargo");
            build.args(["build", "--quiet", "--message-format=json-render-diagnostics"]).args(profile);
            let done = build.args(["--package", package]).current_dir(root).stderr(Stdio::inherit()).output()?;
            let built = if done.status.success() { executable(&done.stdout, &folder, package) } else { None };
            let Some((built, program)) = built else {
                return Err(Command::new("cargo").arg(name).args(args).exec().into());
            };
            if let Some(state) = state(root, &program, start, true) {
                fs::write(&known, format!("{built}\n{state}"))?;
            }
            program
        }
    };
    Err(Command::new(program).args(first).args(args).exec().into())
}

// An alias that only builds one package and runs its program.
struct Run<'a> {
    profile: &'a [&'a str],
    // Where in target/ Cargo puts what this profile builds.
    folder: &'a str,
    package: &'a str,
    first: &'a [&'a str],
}

fn recognised<'a>(words: &'a [&'a str]) -> Option<Run<'a>> {
    let ["run", "--quiet", ref rest @ ..] = words[..] else { return None };
    let (length, folder) = match *rest {
        ["--release", ..] => (1, "release"),
        ["--profile", name, ..] => (2, profile_folder(name)?),
        _ => return None,
    };
    let (profile, rest) = rest.split_at(length);
    let ["--package", package, "--", ref first @ ..] = rest[..] else { return None };
    Some(Run { profile, folder, package, first })
}

fn profile_folder(name: &str) -> Option<&str> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    match name {
        "dev" => Some("debug"),
        // Built-in names that don't have a folder of their own stay with Cargo.
        "test" | "bench" | "doc" | "debug" => None,
        _ => (!name.is_empty() && name.chars().all(is_name)).then_some(name),
    }
}

// The program that a build made, as its messages say: the only one, or the one with the package's name.
fn executable(messages: &[u8], folder: &Path, package: &str) -> Option<(String, PathBuf)> {
    let lines = messages.split(|byte| *byte == b'\n').filter_map(|line| serde_json::from_slice::<Value>(line).ok());
    let is_program = |said: &Value| said["reason"] == "compiler-artifact" && said["target"]["kind"][0] == "bin";
    let built: Vec<PathBuf> =
        lines.filter(is_program).filter_map(|said| said["executable"].as_str().map(PathBuf::from)).collect();
    let program = match &built[..] {
        [only] => only,
        all => all.iter().find(|program| program.file_name().is_some_and(|name| name == package))?,
    };
    let name = program.file_name()?.to_str()?;
    // Settings may put it elsewhere, and then only Cargo knows where.
    let here = folder.join(name);
    (here.canonicalize().ok()? == program.canonicalize().ok()?).then(|| (name.to_string(), here))
}

fn external_env(source: &str) -> bool {
    source.match_indices("env").any(|(i, _)| {
        let rest = source[i + 3..].trim_start();
        rest.starts_with('/') || rest.starts_with('!') && !rest.starts_with("!(\"CARGO_PKG_VERSION\")")
    })
}

// Only Cargo knows what a build script reads.
fn names_script(manifest: &str) -> bool {
    let mut keys = manifest.lines().filter_map(|line| Some(line.split_once('=')?.0.trim()));
    keys.any(|key| ["build", "package.build"].contains(&key))
}

fn state(root: &Path, program: &Path, start: SystemTime, publishing: bool) -> Option<String> {
    let mut seen = Vec::new();
    let built_from = fs::read_to_string(program.with_extension("d")).ok()?;
    let (_, code) = built_from.lines().next()?.split_once(": ")?;
    if code.is_empty() {
        return None;
    }
    let code = code.replace("\\ ", "\0");
    let files = code.split(' ').filter(|file| !file.is_empty()).map(|file| root.join(file.replace('\0', " ")));
    let mut files: Vec<PathBuf> = files.collect();
    let is_known = |file: &PathBuf| fs::read(file).is_ok_and(|text| !external_env(&String::from_utf8_lossy(&text)));
    if publishing && !files.iter().all(is_known) {
        return None;
    }
    let folders: BTreeSet<&Path> = files.iter().filter_map(|file| file.parent()).collect();
    let manifest = |folder: &&Path| folder.ancestors().map(|at| at.join("Cargo.toml")).find(|file| file.is_file());
    let manifests: BTreeSet<PathBuf> = folders.iter().filter_map(manifest).collect();
    for manifest in manifests {
        let has_script = manifest.with_file_name("build.rs").exists()
            || publishing && names_script(&fs::read_to_string(&manifest).ok()?);
        if has_script {
            return None;
        }
        files.push(manifest);
    }
    for file in files.into_iter().chain(SETUP.map(|file| root.join(file))) {
        match fs::metadata(&file) {
            Ok(about) if about.modified().ok()? > start => return None,
            Ok(about) => seen.push((file, Some((about.len(), about.modified().ok()?)))),
            Err(_) => seen.push((file, None)),
        }
    }
    let about = fs::metadata(program).ok()?;
    Some(digest(("fast-v3", seen, about.len(), about.modified().ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_a_run_of_one_package_is_recognised() {
        let read = |alias: &str| {
            let words: Vec<&str> = alias.split(' ').collect();
            let said = |run: Run| format!("{} {} {} {:?}", run.profile.join(" "), run.folder, run.package, run.first);
            recognised(&words).map(said)
        };
        let is = |alias: &str, wanted: &str| assert_eq!(read(alias).as_deref(), Some(wanted), "{alias}");
        is("run --quiet --release --package p --", "--release release p []");
        is("run --quiet --profile agent --package tools --", "--profile agent agent tools []");
        is("run --quiet --profile ship --package w -- plan.needs", "--profile ship ship w [\"plan.needs\"]");
        is("run --quiet --profile dev --package p --", "--profile dev debug p []");
        is("run --quiet --profile release --package p --", "--profile release release p []");
        for alias in [
            "run --quiet --release --",
            "run --quiet --package p --",
            "run --release --package p --",
            "run --quiet --profile agent --",
            "run --quiet --profile --package p --",
            "run --quiet --profile ../x --package p --",
            "run --quiet --profile test --package p --",
            "run --quiet --profile bench --package p --",
            "run --quiet --profile=agent --package p --",
            "run --quiet --release --profile agent --package p --",
            "run --quiet --profile agent --package p --features f --",
            "run --quiet --profile agent --package p",
            "build --quiet --profile agent --package p --",
        ] {
            assert_eq!(read(alias), None, "{alias}");
        }
    }

    #[test]
    fn every_change_is_seen() -> Result<()> {
        let root = crate::tests::folder("fast with spaces");
        fs::create_dir_all(root.join("tools"))?;
        let (program, code) = (root.join("program"), root.join("a b.rs"));
        fs::write(&program, "program")?;
        fs::write(&code, "code")?;
        fs::write(root.join("program.d"), format!("program: {}\n", code.display().to_string().replace(' ', "\\ ")))?;
        let later = || SystemTime::now() + Duration::from_secs(9);
        let mut states = vec![state(&root, &program, later(), true)];
        assert!(states[0].is_some() && states[0] == state(&root, &program, later(), true));
        for file in ["a b.rs", "Cargo.lock", "Cargo.toml", "tools/Cargo.toml", "program"] {
            fs::write(root.join(file), format!("changed {file}"))?;
            let new = state(&root, &program, later(), true);
            assert!(new.is_some() && !states.contains(&new), "{file}");
            states.push(new);
        }
        fs::remove_file(&code)?;
        assert!(!states.contains(&state(&root, &program, later(), true)), "a file that is gone");
        fs::write(&code, "code")?;
        assert_eq!(state(&root, &program, SystemTime::now() - Duration::from_secs(9), true), None);
        Ok(fs::remove_dir_all(root)?)
    }
}
