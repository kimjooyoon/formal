//! `setup` and `clean`: the provers, and the space that they take.
//!
//! One folder for each Rattle commit, in the user's cache, holds AnTT's executable
//! and libraries, and Z3. `.tools` in each repository and worktree links to it.
//!
//! `setup` downloads that folder, as a package whose SHA-256 the specification gives.
//! `setup --build` makes it from the sources, and `pack` makes the package.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::{Result, builds, output, rules, run};

pub const ANTT: &str = ".tools/antt";
pub const Z3: &str = ".tools/z3";

/// What differs between the systems that have a package: the SHA-256 of the package,
/// and the name and the SHA-256 of Z3's own release for it.
const PLATFORMS: [(&str, &str, &str, &str); 2] = [
    ("linux-x86_64", rules::PACKAGE_LINUX, "manylinux_2_27_x86_64", rules::Z3_LINUX),
    ("macos-aarch64", rules::PACKAGE_MACOS, "macosx_13_0_arm64", rules::Z3_MACOS),
];

fn platform() -> Result<(&'static str, &'static str, &'static str, &'static str)> {
    let this = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    PLATFORMS.into_iter().find(|platform| platform.0 == this).ok_or(format!("no package for {this}").into())
}

/// Downloads a file into the cache, and holds it against its SHA-256.
fn download(url: &str, sha256: &str) -> Result<PathBuf> {
    let file = cache()?.join(format!("download-{}", std::process::id()));
    fs::create_dir_all(cache()?)?;
    run(Command::new("curl").args(["-fsSL", "--retry", "3", "-o"]).arg(&file).arg(url))?;
    let found = sum(&file)?;
    if found != sha256 {
        fs::remove_file(&file)?;
        return Err(format!("{url}: the SHA-256 is {found}, and has to be {sha256}").into());
    }
    Ok(file)
}

fn sum(file: &Path) -> Result<String> {
    let line = output(Command::new("shasum").args(["-a", "256"]).arg(file))?;
    Ok(line.split_whitespace().next().ok_or("shasum: no answer")?.to_string())
}

/// Puts a finished folder in its place, at once, so that a setup cut short isn't taken for done.
fn install(made: &Path) -> Result<()> {
    let home = home()?;
    if home.exists() {
        fs::remove_dir_all(&home)?;
    }
    fs::rename(made, home)?;
    link(Path::new("."))
}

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

/// Are the provers there? If so, `.tools` leads to them.
pub fn installed() -> Result<()> {
    if !home()?.join("antt").exists() {
        return Err("the provers aren't installed\nnext: cargo formal setup".into());
    }
    link(Path::new("."))
}

pub fn setup() -> Result<Value> {
    if installed().is_err() {
        let (name, sha256, ..) = platform().map_err(|e| format!("{e}\nnext: cargo formal setup --build"))?;
        let url = format!("{}/checker-{}/{name}.tar.gz", rules::PACKAGES, rules::RATTLE_COMMIT);
        let package = download(&url, sha256)?;
        let made = package.with_extension("made");
        fs::create_dir_all(&made)?;
        run(Command::new("tar").arg("-xzf").arg(&package).arg("-C").arg(&made))?;
        fs::remove_file(package)?;
        install(&made)?;
    }
    Ok(json!({"ok": "setup"}))
}

/// Makes the provers' folder from the sources.
pub fn build() -> Result<Value> {
    let (free, memory) = (free_mib()?, memory_mib()?);
    if free < rules::MIN_FREE_MIB {
        return Err(format!("{free} MiB of disk are free, and {} are needed", rules::MIN_FREE_MIB).into());
    }
    if memory < rules::MIN_MEMORY_MIB {
        eprintln!("warning: {memory} MiB of memory, and a build without swapping takes {}", rules::MIN_MEMORY_MIB);
    }
    let (_, _, z3, z3_sha256) = platform()?;
    let work = cache()?.join(format!("build-{}", std::process::id()));
    let (rattle, made) = (work.join("rattle"), work.join("made"));
    fs::create_dir_all(&rattle)?;
    let git = |args: &[&str]| run(Command::new("git").arg("-C").arg(&rattle).args(args));
    git(&["init", "-q"])?;
    // Mathlib is most of AnTT's folder, and we don't use it.
    git(&["sparse-checkout", "set", "--no-cone", "/antt/", "!/antt/mathlib/"])?;
    git(&["remote", "add", "origin", rules::RATTLE])?;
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

    let url = "https://github.com/Z3Prover/z3/releases/download/z3-5.5.0/z3_solver-5.5.0.0";
    let wheel = download(&format!("{url}-py3-none-{z3}.whl"), z3_sha256)?;
    run(Command::new("unzip").args(["-q", "-d"]).arg(work.join("z3")).arg(&wheel))?;
    fs::remove_file(wheel)?;
    fs::create_dir_all(made.join("rattle/antt"))?;
    fs::rename(source.join("target/release/antt"), made.join("antt"))?;
    fs::rename(work.join("z3/z3_solver-5.5.0.0.data/data/bin/z3"), made.join("z3"))?;
    run(Command::new("chmod").arg("+x").arg(made.join("z3")))?;
    // (-L: some of the library's files are links to others outside it)
    let kept = ["lib", "LICENSE", "NOTICE.md"].map(|kept| source.join(kept));
    run(Command::new("cp").arg("-RL").args(kept).arg(made.join("rattle/antt")))?;
    install(&made)?;
    fs::remove_dir_all(work)?;
    Ok(json!({"ok": "setup --build"}))
}

/// Makes the package that `setup` downloads.
pub fn pack() -> Result<Value> {
    installed()?;
    let package = Path::new("target").join(format!("{}.tar.gz", platform()?.0));
    run(Command::new("tar").arg("-czf").arg(&package).arg("-C").arg(home()?).arg("."))?;
    Ok(json!({"ok": "pack", "sha256": sum(&package)?, "file": package.display().to_string()}))
}

/// Deletes large builds, and the provers of other versions, which `setup` gets again in seconds.
pub fn clean() -> Result<Value> {
    let builds = builds::clean()?;
    let mut provers = Vec::new();
    for entry in fs::read_dir(cache()?)? {
        let path = entry?.path();
        let version = path.file_name().is_some_and(|name| name.len() == rules::RATTLE_COMMIT.len());
        if version && path != home()? {
            fs::remove_dir_all(&path)?;
            provers.push(path.display().to_string());
        }
    }
    run(Command::new("git").args(["worktree", "prune"]))?;
    Ok(json!({"ok": "clean", "builds": builds, "provers": provers, "free_mib": free_mib()?}))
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
