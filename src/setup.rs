use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, builds, output, rules, run};

pub const ANTT: &str = ".tools/antt";
pub const Z3: &str = ".tools/z3";

mod pair;

const PLATFORMS: [(&str, &str, &str, &str); 2] = [
    ("linux-x86_64", rules::PACKAGE_LINUX, "manylinux_2_27_x86_64", rules::Z3_LINUX),
    ("macos-aarch64", rules::PACKAGE_MACOS, "macosx_13_0_arm64", rules::Z3_MACOS),
];

fn platform() -> Result<(&'static str, &'static str, &'static str, &'static str)> {
    let this = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    PLATFORMS.into_iter().find(|platform| platform.0 == this).ok_or(fault!("no_package", "platform": this))
}

fn download(url: &str, sha256: &str) -> Result<PathBuf> {
    let file = cache()?.join(format!("download-{}", std::process::id()));
    fs::create_dir_all(cache()?)?;
    run(Command::new("curl").args(["-fsSL", "--retry", "3", "-o"]).arg(&file).arg(url))?;
    let found = sum(&file)?;
    if found != sha256 {
        fs::remove_file(&file)?;
        return Err(fault!("other_sha256", "url": url, "found": found, "wanted": sha256));
    }
    Ok(file)
}

pub fn sum(file: &Path) -> Result<String> {
    let line = output(Command::new("shasum").args(["-a", "256"]).arg(file))?;
    Ok(line.split_whitespace().next().ok_or(fault!("no_answer", "program": "shasum"))?.to_string())
}

fn install(made: &Path) -> Result<()> {
    let home = home()?;
    if home.exists() {
        fs::remove_dir_all(&home)?;
    }
    fs::rename(made, home)?;
    link(Path::new("."))
}

pub fn cache() -> Result<PathBuf> {
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(cache) => PathBuf::from(cache),
        None => Path::new(&std::env::var_os("HOME").ok_or(fault!("no_home"))?).join(".cache"),
    };
    Ok(cache.join("formal"))
}

fn home() -> Result<PathBuf> {
    Ok(cache()?.join(rules::RATTLE_COMMIT))
}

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

pub fn installed() -> Result<()> {
    if !home()?.join("antt").exists() {
        return Err(fault!("no_provers").next(&["setup"]));
    }
    link(Path::new("."))
}

pub fn setup() -> Result<Value> {
    if installed().is_err() {
        let (name, sha256, ..) = platform().map_err(|fault| fault.next(&["setup", "--build"]))?;
        let url = format!("{}/checker-{}/{name}.tar.gz", rules::PACKAGES, rules::RATTLE_COMMIT);
        let package = download(&url, sha256)?;
        let made = package.with_extension("made");
        fs::create_dir_all(&made)?;
        run(Command::new("tar").arg("-xzf").arg(&package).arg("-C").arg(&made))?;
        fs::remove_file(package)?;
        install(&made)?;
    }
    Ok(json!({"ok":true}))
}

pub fn build() -> Result<Value> {
    let (free, memory) = (free_mib()?, memory_mib()?);
    if free < rules::MIN_FREE_MIB {
        return Err(fault!("disk_full", "free_mib": free, "needed_mib": rules::MIN_FREE_MIB).next(&["clean"]));
    }
    if memory < rules::MIN_MEMORY_MIB {
        eprintln!("{}", json!({"warning":"swaps","memory_mib":memory,"needed_mib":rules::MIN_MEMORY_MIB}));
    }
    let (_, _, z3, z3_sha256) = platform()?;
    let work = cache()?.join(format!("build-{}", std::process::id()));
    let (rattle, made) = (work.join("rattle"), work.join("made"));
    fs::create_dir_all(&rattle)?;
    let git = |args: &[&str]| run(Command::new("git").arg("-C").arg(&rattle).args(args));
    git(&["init", "-q"])?;
    git(&["sparse-checkout", "set", "--no-cone", "/antt/", "!/antt/mathlib/"])?;
    git(&["remote", "add", "origin", rules::RATTLE])?;
    git(&["fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", rules::RATTLE_COMMIT])?;
    git(&["checkout", "-q", "FETCH_HEAD"])?;

    let source = rattle.join("antt");
    let pinned = fs::read_to_string(source.join("rust-toolchain.toml"))?;
    let toolchain = pinned
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .ok_or(fault!("no_channel", "file": "rust-toolchain.toml"))?;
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
    let kept = ["lib", "LICENSE", "NOTICE.md"].map(|kept| source.join(kept));
    run(Command::new("cp").arg("-RL").args(kept).arg(made.join("rattle/antt")))?;
    install(&made)?;
    fs::remove_dir_all(work)?;
    Ok(json!({"ok":true}))
}

pub fn pack(args: &[&str]) -> Result<Value> {
    if !args.is_empty() {
        return pair::inspect(args);
    }
    installed()?;
    let package = Path::new("target").join(format!("{}.tar.gz", platform()?.0));
    run(Command::new("tar").arg("-czf").arg(&package).arg("-C").arg(home()?).arg("."))?;
    Ok(json!({"sha256":sum(&package)?,"package":package}))
}

pub fn clean() -> Result<Value> {
    let mut done = builds::clean()?;
    for entry in fs::read_dir(cache()?)? {
        let path = entry?.path();
        let version = path.file_name().is_some_and(|name| name.len() == rules::RATTLE_COMMIT.len());
        if version && path != home()? {
            fs::remove_dir_all(&path)?;
            done.push(json!({"deleted":path}));
        }
    }
    run(Command::new("git").args(["worktree", "prune"]))?;
    Ok(json!({"cleaned":done,"free_mib":free_mib()?}))
}

pub fn free_mib() -> Result<u64> {
    let table = output(Command::new("df").args(["-Pm", "."]))?;
    let free = table.lines().last().and_then(|line| line.split_whitespace().nth(3));
    let free = free.ok_or(fault!("no_answer", "program": "df"))?;
    Ok(free.parse()?)
}

fn memory_mib() -> Result<u64> {
    if let Ok(table) = fs::read_to_string("/proc/meminfo") {
        let total = table.split_whitespace().nth(1).ok_or(fault!("no_answer", "file": "/proc/meminfo"))?;
        return Ok(total.parse::<u64>()? / 1024);
    }
    Ok(output(Command::new("sysctl").args(["-n", "hw.memsize"]))?.parse::<u64>()? / 1024 / 1024)
}
