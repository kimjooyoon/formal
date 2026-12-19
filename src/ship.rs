//! From a change to a green CI: `test`, `ship`, `try`, `spread` and `new`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use crate::{Result, attack, builds, check, docs, output, rules, run};

const CLIPPY: [&str; 6] = ["clippy", "--release", "--all-targets", "--", "-D", "warnings"];

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    output(Command::new("git").arg("-C").arg(folder).args(args))
}

/// Runs Cargo, and shows what it prints only if it fails.
fn cargo(folder: &Path, config: Option<&str>, args: &[&str]) -> Result<()> {
    let mut command = Command::new("cargo");
    command.current_dir(folder).args(args.first());
    if let Some(config) = config {
        command.args(["--config", config]);
    }
    let output = command.args(&args[1..]).output()?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = text.lines().collect();
    Err(format!("cargo {} in {}\n{}", args[0], folder.display(), lines[lines.len().saturating_sub(60)..].join("\n"))
        .into())
}

/// Checks the Rust code here, if there is more than this tool.
pub fn test(folder: &Path, config: Option<&str>) -> Result<()> {
    if !folder.join("src").exists() {
        return Ok(());
    }
    if config.is_none() {
        cargo(folder, None, &["fmt", "--check"])?;
    }
    cargo(folder, config, &CLIPPY)?;
    cargo(folder, config, &["test", "--release"])?;
    println!("ok: the Rust code of {}", folder.canonicalize()?.display());
    Ok(())
}

/// Generates, checks, commits and pushes all that is here, and waits for the CI.
pub fn ship(message: &str) -> Result<()> {
    if message.trim().is_empty() {
        return Err("say what changed: cargo formal ship MESSAGE".into());
    }
    let here = Path::new(".");
    git(here, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let base = format!("origin/{}", rules::BASE_BRANCH);
    if git(here, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_err() {
        return Err(format!("{base} has commits that aren't here\nnext: git rebase {base}").into());
    }
    docs::generate()?;
    cargo(here, None, &["fmt"])?;
    check::check(false)?;
    attack::attack()?;
    test(here, None)?;
    git(here, &["add", "-A"])?;
    if git(here, &["diff", "--cached", "--quiet"]).is_err() {
        println!("{}", git(here, &["diff", "--cached", "--stat"])?);
        git(here, &["commit", "-q", "-m", message])?;
    }
    git(here, &["push", "-q", "origin", &format!("HEAD:{}", rules::BASE_BRANCH)])?;
    watch(here)
}

/// Waits for what GitHub runs for the commit that is here.
fn watch(folder: &Path) -> Result<()> {
    let (url, commit) = (git(folder, &["remote", "get-url", "origin"])?, git(folder, &["rev-parse", "HEAD"])?);
    let name = url.trim_start_matches("https://github.com/").trim_end_matches(".git").to_string();
    let owner = name.split('/').next().unwrap_or_default();
    // The account that owns the repository, if it is logged in, and not whichever is active.
    let token = output(Command::new("gh").args(["auth", "token", "-u", owner]));
    let gh = |args: &[&str]| {
        let mut command = Command::new("gh");
        if let Ok(token) = &token {
            command.env("GH_TOKEN", token);
        }
        output(command.args(args).args(["-R", &name]))
    };
    const ROW: &str = r#".[] | [.status, .conclusion, .databaseId, .workflowName,
        ((.updatedAt | fromdate) - (.startedAt | fromdate))] | map(tostring) | join("\t")"#;
    const FIELDS: &str = "status,conclusion,databaseId,workflowName,startedAt,updatedAt";
    let mut quiet = 0;
    for _ in 0..300 {
        let runs = gh(&["run", "list", "--commit", &commit, "--json", FIELDS, "--jq", ROW])?;
        let runs: Vec<Vec<&str>> = runs.lines().map(|run| run.split('\t').collect()).collect();
        // (a workflow may start a little after the first one)
        quiet = if runs.iter().all(|run| run[0] == "completed") { quiet + 1 } else { 0 };
        if quiet >= if runs.is_empty() { 20 } else { 2 } {
            if runs.is_empty() {
                return Err(format!("{name}: no CI started for {commit}").into());
            }
            runs.iter().for_each(|run| println!("{name}: {} {} in {} s", run[3], run[1], run[4]));
            let Some(failed) = runs.iter().find(|run| !["success", "skipped"].contains(&run[1])) else { return Ok(()) };
            let log = gh(&["run", "view", failed[2], "--log-failed"])?;
            let lines: Vec<&str> = log.lines().map(|line| line.rsplit('\t').next().unwrap_or(line)).collect();
            return Err(format!("{name}: {}\n{}", failed[3], lines[lines.len().saturating_sub(40)..].join("\n")).into());
        }
        sleep(Duration::from_secs(3));
    }
    Err(format!("{name}: the CI is still running after 15 minutes").into())
}

/// The other checkouts on this computer that depend on this repository, and its address.
fn users() -> Result<(String, Vec<PathBuf>)> {
    let url = git(Path::new("."), &["remote", "get-url", "origin"])?.trim_end_matches(".git").to_string();
    let here = Path::new(".").canonicalize()?;
    let uses = |folder: &PathBuf| {
        // (in a worktree, `.git` is a file; its main checkout is enough)
        *folder != here
            && folder.join(".git").is_dir()
            && fs::read_to_string(folder.join("Cargo.lock")).is_ok_and(|lock| lock.contains(&format!("git+{url}#")))
    };
    let users = builds::known()?.into_iter().filter(uses).collect();
    Ok((url, users))
}

fn package(folder: &Path) -> Result<String> {
    let toml = fs::read_to_string(folder.join("Cargo.toml"))?;
    let name = toml.lines().find_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'));
    Ok(name.ok_or("Cargo.toml has no name")?.to_string())
}

/// Tests every repository that uses this one with what is here now, before it is pushed.
pub fn try_users() -> Result<()> {
    let (url, users) = users()?;
    let here = Path::new(".").canonicalize()?;
    let config = format!("patch.\"{url}\".{}.path={:?}", package(&here)?, here.display().to_string());
    for user in &users {
        let lock = user.join("Cargo.lock");
        let before = fs::read(&lock)?;
        let result = test(user, Some(&config));
        fs::write(&lock, before)?;
        result?;
    }
    println!("ok: {} repositories work with this", users.len());
    Ok(())
}

/// Moves every repository that uses this one to the commit that is here, and ships it.
pub fn spread(message: &str) -> Result<()> {
    let here = Path::new(".").canonicalize()?;
    let commit = git(&here, &["rev-parse", "HEAD"])?;
    if git(&here, &["branch", "-r", "--contains", &commit])?.is_empty() {
        return Err("this commit isn't on GitHub\nnext: cargo formal ship MESSAGE".into());
    }
    let (name, mut failed) = (package(&here)?, Vec::new());
    for user in users()?.1 {
        let update = || -> Result<()> {
            if !git(&user, &["status", "--short"])?.is_empty() {
                return Err("it has uncommitted work".into());
            }
            git(&user, &["pull", "-q", "--ff-only"])?;
            cargo(&user, None, &["update", &name, "--precise", &commit])?;
            // (its own version of this tool, which may be the one that was just updated)
            let formal = ["run", "--quiet", "--release", "--bin", "formal", "--", "ship", message];
            run(Command::new("cargo").current_dir(&user).env_remove("FORMAL_ROOT").args(formal))
        };
        if let Err(error) = update() {
            println!("failed: {}: {error}", user.display());
            failed.push(user.display().to_string());
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("not updated: {}", failed.join(", ")).into()) }
}

/// Makes a repository next to this one, with the same setup. Nothing is published.
pub fn new(name: &str, description: &str) -> Result<()> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(format!("{name}: use lowercase letters, digits and dashes").into());
    }
    let folder = Path::new("..").canonicalize()?.join(name);
    if folder.exists() {
        return Err(format!("{} is there already", folder.display()).into());
    }
    let url = git(Path::new("."), &["remote", "get-url", "origin"])?;
    let (owner, _) = url.rsplit_once('/').ok_or("the address of origin has no owner")?;
    let toml = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\
         description = {description:?}\n\n[[bin]]\nname = \"formal\"\npath = \"tools/formal.rs\"\n\n\
         [dependencies]\nformal = {{ git = \"https://github.com/kimjooyoon/formal\" }}\n\n\
         [profile.release]\noverflow-checks = true\n"
    );
    let project = fs::read_to_string("spec/antt/antt-project.json")?.replace(&package(Path::new("."))?, name);
    let lib = format!(
        "-- {description}.\n\n--@doc README.md 10\n-- # {name}\n--\n-- {description}\n\n--@doc AGENTS.md 10\n\
         -- Run `cargo formal status`, and do what it says under `next`.\n--\n\
         -- Files that say \"Generated\" on top come from the formal sources that they name. Write tools in Rust.\n\n\
         --@doc CLAUDE.md 10\n-- @AGENTS.md\n"
    );
    let attacks = format!("attack README.md: edit a generated document\n- # {name}\n+ # not {name}\n");
    let alias = "[alias]\nformal = \"run --quiet --release --bin formal --\"\n";
    let main = "fn main() -> std::process::ExitCode {\n    formal::main()\n}\n";
    for (path, text) in [
        ("Cargo.toml", toml.as_str()),
        (".cargo/config.toml", alias),
        ("tools/formal.rs", main),
        ("spec/antt/antt-project.json", &project),
        ("spec/antt/src/Lib.antt", &lib),
        ("spec/attacks.txt", &attacks),
        ("rustfmt.toml", include_str!("../rustfmt.toml")),
        (".gitignore", include_str!("../.gitignore")),
        (".github/workflows/check.yml", WORKFLOW),
    ] {
        let path = folder.join(path);
        fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        fs::write(path, text)?;
    }
    git(&folder, &["init", "-q", "-b", rules::BASE_BRANCH])?;
    // The same author and login as here.
    let settings = git(Path::new("."), &["config", "--local", "--get-regexp", "^(user|credential)\\."])?;
    for (key, value) in settings.lines().map(|line| line.split_once(' ').unwrap_or((line, ""))) {
        git(&folder, &["config", "--local", "--add", key, value])?;
    }
    git(&folder, &["remote", "add", "origin", &format!("{owner}/{name}")])?;
    let formal = ["run", "--quiet", "--release", "--bin", "formal", "--", "gen"];
    run(Command::new("cargo").current_dir(&folder).env_remove("FORMAL_ROOT").args(formal))?;
    println!("ok: {}\nnext: make {owner}/{name} on GitHub, then cargo formal ship MESSAGE", folder.display());
    Ok(())
}

const WORKFLOW: &str = "\
name: check
on:
  push:
    branches: [main]
  pull_request:
  workflow_dispatch:
permissions:
  contents: read
concurrency:
  group: ${{ github.workflow }}-${{ github.ref }}
  cancel-in-progress: true
jobs:
  check:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@v4
      - uses: kimjooyoon/formal@main
";
