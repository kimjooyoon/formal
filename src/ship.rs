//! From a change to a green CI: `test`, `ship`, `try`, `spread`, `release` and `new`.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::{Result, attack, builds, check, docs, output, record, rules};

/// Compiling with all optimizations takes longer than most tests. A repository whose tests compute a lot says so in its
/// `[profile.dev]`.
const TEST: [&str; 3] = ["test", "--config", "profile.dev.debug=false"];
const CLIPPY: [&str; 8] =
    ["clippy", "--target-dir", "target/clippy", "--release", "--all-targets", "--", "-D", "warnings"];

/// How many lines of what is wrong an agent gets: the first errors mostly cause the others.
const SHOWN: usize = 24;

pub fn git(folder: &Path, args: &[&str]) -> Result<String> {
    output(Command::new("git").arg("-C").arg(folder).args(args))
}

/// Runs Cargo, and gives its time and what it compiled, or else what is wrong.
pub fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<String> {
    record::timed(args[0], folder, || run_cargo(folder, config, args))
}

fn run_cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<String> {
    let mut command = Command::new("cargo");
    command.current_dir(folder).args(args.first());
    config.iter().for_each(|config| _ = command.args(["--config", config]));
    let start = Instant::now();
    let output = command.args(&args[1..]).output()?;
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    let mut compiled = Vec::new();
    let is_news = |line: &&str| {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or_default();
        if ["Compiling", "Checking"].contains(&first) {
            compiled.extend(words.next().map(str::to_string));
        }
        let usual =
            ["Compiling", "Checking", "Finished", "Running", "Updating", "Downloading", "Downloaded", "Locking"];
        !usual.contains(&first) && !line.ends_with("... ok") && !line.is_empty()
    };
    let news: Vec<&str> = text.lines().filter(is_news).collect();
    if output.status.success() {
        let seconds = start.elapsed().as_millis() as f64 / 1000.0;
        return Ok(format!("{} {seconds} s {}", args[0], compiled.join(" ")).trim_end().into());
    }
    let news = news[..news.len().min(SHOWN)].join("\n");
    Err(format!("cargo {} in {}\n{news}", args[0], folder.display()).into())
}

/// Checks the Rust code here, if there is more than this tool.
pub fn test(folder: &Path, config: &[String]) -> Result<String> {
    if !folder.join("src").exists() {
        return Ok("ok".into());
    }
    // What passed on this machine, or in an earlier run of the CI, passes again.
    let (state, tested) = (code(folder)?, folder.join("target/tested"));
    if config.is_empty() {
        if fs::read_to_string(&tested).is_ok_and(|tested| tested == state) {
            return Ok("ok".into());
        }
        cargo(folder, &[], &["fmt", "--check"])?;
    }
    // (two builds in one folder would wait for each other)
    let works = [&CLIPPY[..], &TEST].map(|args| move || cargo(folder, config, args));
    let done = side_by_side(works.into()).map_err(|errors| once(&errors.to_string()))?;
    if config.is_empty() {
        fs::write(tested, state)?;
    }
    Ok(format!("ok: {}", done.join(", ")))
}

/// Code that doesn't compile fails twice, for Clippy and for the tests. This leaves every error out but the first time.
fn once(errors: &str) -> String {
    let is_error = |line: &str| line.starts_with("error");
    let (mut seen, mut is_new) = (BTreeSet::new(), true);
    let new = errors.lines().filter(|line| {
        is_new = if is_error(line) { seen.insert(*line) } else { is_new || line.starts_with("cargo ") };
        is_new
    });
    new.collect::<Vec<_>>().join("\n")
}

/// A hash of the compiler and of every file that the tests can depend on. This tool isn't among them.
fn code(folder: &Path) -> Result<String> {
    let mut hasher = DefaultHasher::new();
    output(Command::new("rustc").current_dir(folder).arg("-vV"))?.hash(&mut hasher);
    let files = git(folder, &["ls-files", "--cached", "--others", "--exclude-standard"])?;
    let mut files: Vec<&str> = files.lines().collect();
    files.sort();
    files.dedup();
    for file in files {
        let path = folder.join(file);
        if ["spec/", "tools/", ".github/"].iter().any(|other| file.starts_with(other))
            || file.ends_with(".md")
            || !path.is_file()
        {
            continue;
        }
        file.hash(&mut hasher);
        if file == "Cargo.lock" {
            let is_tool = |package: &&str| {
                ["formal", "tools"].iter().any(|tool| package.starts_with(&format!("\nname = \"{tool}\"\n")))
            };
            let lock = fs::read_to_string(path)?;
            lock.split("[[package]]").filter(|package| !is_tool(package)).for_each(|package| package.hash(&mut hasher));
        } else {
            fs::read(path)?.hash(&mut hasher);
        }
    }
    Ok(format!("{:016x}", hasher.finish()))
}

/// Publishes all that is here, and waits for the CI.
pub fn ship(message: &str) -> Result<String> {
    publish(message)?;
    shipped()
}

fn shipped() -> Result<String> {
    let here = Path::new(".");
    let ci = watch(here)?;
    record::record("ci", here, ci.parse().ok());
    Ok(format!("ok: {} {}, CI {ci} s", package(here)?, git(here, &["rev-parse", "--short", "HEAD"])?))
}

/// Commits and pushes all that is here. Gives the changed files.
fn publish(message: &str) -> Result<Vec<String>> {
    prepare()?;
    push(message)
}

/// Generates and checks all that is here.
fn prepare() -> Result<String> {
    let here = Path::new(".");
    git(here, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let base = format!("origin/{}", rules::BASE_BRANCH);
    if git(here, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_err() {
        return Err(format!("{base} has commits that aren't here\nnext: git rebase {base}").into());
    }
    docs::generate()?;
    cargo(here, &[], &["fmt"])?;
    let works = [check_here, attack_here, || test(Path::new("."), &[])];
    side_by_side(works.map(|work| move || work()).into())?;
    Ok("ok".into())
}

fn push(message: &str) -> Result<Vec<String>> {
    if message.trim().is_empty() {
        return Err("say what changed: cargo formal ship MESSAGE".into());
    }
    let here = Path::new(".");
    git(here, &["add", "-A"])?;
    let mut files: Vec<String> = Vec::new();
    if git(here, &["diff", "--cached", "--quiet"]).is_err() {
        files = git(here, &["diff", "--cached", "--name-only"])?.lines().map(String::from).collect();
        git(here, &["commit", "-q", "-m", message])?;
    }
    git(here, &["push", "-q", "origin", &format!("HEAD:{}", rules::BASE_BRANCH)])?;
    Ok(files)
}

fn check_here() -> Result<String> {
    record::timed("check", Path::new("."), || check::check(false))
}

fn attack_here() -> Result<String> {
    record::timed("attack", Path::new("."), attack::attack)
}

/// Does all of these at once, and gives what they did, or else every error.
fn side_by_side<W: FnOnce() -> Result<String> + Send>(works: Vec<W>) -> Result<Vec<String>> {
    let results: Vec<std::result::Result<String, String>> = thread::scope(|scope| {
        let running: Vec<_> = works.into_iter().map(|work| scope.spawn(|| work().map_err(|e| e.to_string()))).collect();
        running.into_iter().map(|work| work.join().expect("no panic")).collect()
    });
    let errors: Vec<String> = results.iter().filter_map(|result| result.as_ref().err().cloned()).collect();
    let done: Vec<String> = results.into_iter().flatten().collect();
    match errors.join("\n") {
        none if none.is_empty() => Ok(done),
        errors if done.is_empty() => Err(errors.into()),
        errors => Err(format!("{errors}\nbut this worked: {}", done.join(", ")).into()),
    }
}

/// Ships other repositories, each with its own version of this tool.
pub fn ship_all(message: &str, folders: Vec<PathBuf>) -> Result<String> {
    let ship = |folder: PathBuf| move || ship_there(&folder, message);
    Ok(side_by_side(folders.into_iter().map(ship).collect())?.join("\n"))
}

fn ship_there(folder: &Path, message: &str) -> Result<String> {
    let ship = ["formal", "ship", message];
    let output = Command::new("cargo").current_dir(folder).env_remove("FORMAL_ROOT").args(ship).output()?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() {
        return Ok(said.trim().into());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    Err(format!("{}: {said}{errors}", folder.display()).trim().into())
}

/// The whole way of a change: the repositories that use this one work with it, it is on GitHub, and they have it.
pub fn release(message: &str, with: &[PathBuf]) -> Result<String> {
    are_clean(&users()?.1, with)?;
    side_by_side(vec![try_users as fn() -> Result<String>, prepare])?;
    push(message)?;

    // The users are tested already, so they don't wait for the CI of this one.
    let works: [Box<dyn FnOnce() -> Result<String> + Send>; 2] =
        [Box::new(shipped), Box::new(|| spread(message, with))];
    let done = side_by_side(works.into())?;
    Ok(done.join("\n"))
}

/// Repositories with uncommitted work, unless they are among those whose work belongs to this change.
fn are_clean(folders: &[PathBuf], with: &[PathBuf]) -> Result<()> {
    if let Some(other) = with.iter().find(|folder| !folders.contains(folder)) {
        return Err(format!("{} doesn't use this repository", other.display()).into());
    }
    for folder in folders.iter().filter(|folder| !with.contains(folder)) {
        if !git(folder, &["status", "--short"])?.is_empty() {
            let next = "if it belongs to this, add the folder after the message";
            return Err(format!("{}: it has uncommitted work\nnext: {next}", folder.display()).into());
        }
    }
    Ok(())
}

/// Waits for what GitHub runs for the commit that is here.
fn watch(folder: &Path) -> Result<String> {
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
            let Some(failed) = runs.iter().find(|run| !["success", "skipped"].contains(&run[1])) else {
                let slowest = runs.iter().filter_map(|run| run[4].parse::<u64>().ok()).max();
                return Ok(slowest.unwrap_or_default().to_string());
            };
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
            // (as committed: a build with a local copy of this repository takes the address out)
            && git(folder, &["show", "HEAD:Cargo.lock"]).is_ok_and(|lock| lock.contains(&format!("git+{url}#")))
    };
    let users = builds::known()?.into_iter().filter(uses).collect();
    Ok((url, users))
}

fn package(folder: &Path) -> Result<String> {
    let url = git(folder, &["remote", "get-url", "origin"])?;
    Ok(url.rsplit('/').next().unwrap_or_default().trim_end_matches(".git").to_string())
}

/// Tests every repository that uses this one with what is here now, before it is pushed.
pub fn try_users() -> Result<String> {
    let (url, users) = users()?;
    let here = Path::new(".").canonicalize()?;
    let config = [format!("patch.\"{url}\".{}.path={:?}", package(&here)?, here.display().to_string())];
    let try_one = |user: PathBuf| {
        let config = config.clone();
        move || {
            let lock = user.join("Cargo.lock");
            let before = fs::read(&lock)?;
            let result = test(&user, &config);
            fs::write(&lock, before)?;
            result.map(|_| user.display().to_string())
        }
    };
    Ok(format!("ok: {}", side_by_side(users.into_iter().map(try_one).collect())?.join(" ")))
}

/// Moves packages in `Cargo.lock` to these commits, and no other ones. Cargo chooses anew for what the package uses, and
/// may go back to a commit that it fetched long ago.
pub fn update(folder: &Path, moved: &BTreeMap<String, String>) -> Result<()> {
    let lock = || Ok::<_, Box<dyn Error>>(commits(&fs::read_to_string(folder.join("Cargo.lock"))?));
    let mut wanted = lock()?;
    wanted.extend(moved.clone());
    for _ in 0..=wanted.len() {
        let now = lock()?;
        // (the moved ones first, since they are what changes the others)
        let wrong = |name: &&String| now.get(*name).is_some_and(|commit| *commit != wanted[*name]);
        let mut all = moved.keys().chain(wanted.keys());
        let Some(wrong) = all.find(wrong) else { return Ok(()) };
        cargo(folder, &[], &["update", wrong, "--precise", &wanted[wrong]])?;
    }
    Err(format!("{}: Cargo.lock doesn't keep its commits", folder.display()).into())
}

/// The packages of a `Cargo.lock` that come from Git, with their commits.
fn commits(lock: &str) -> BTreeMap<String, String> {
    sources(lock).into_iter().map(|(name, (_, commit))| (name, commit)).collect()
}

/// The same packages, with their addresses and commits.
pub fn sources(lock: &str) -> BTreeMap<String, (String, String)> {
    let quoted = |line: &str| line.split('"').nth(1).map(str::to_string);
    let package = |package: &str| {
        let line = |start: &str| package.lines().find(|line| line.starts_with(start)).and_then(quoted);
        let source = line("source = ")?;
        let (address, commit) = source.strip_prefix("git+")?.rsplit_once('#')?;
        Some((line("name = ")?, (address.to_string(), commit.to_string())))
    };
    lock.split("[[package]]").filter_map(package).collect()
}

/// Moves every repository that uses this one to the commit that is here, and ships it.
pub fn spread(message: &str, with: &[PathBuf]) -> Result<String> {
    let here = Path::new(".").canonicalize()?;
    let commit = git(&here, &["rev-parse", "HEAD"])?;
    if git(&here, &["branch", "-r", "--contains", &commit])?.is_empty() {
        return Err("this commit isn't on GitHub\nnext: cargo formal ship MESSAGE".into());
    }
    let moved = BTreeMap::from([(package(&here)?, commit)]);
    let move_one = |user: PathBuf| {
        let moved = &moved;
        move || {
            git(&user, &["pull", "-q", "--ff-only"])?;
            update(&user, moved)?;
            ship_there(&user, message)
        }
    };
    let users = users()?.1;
    are_clean(&users, with)?;
    Ok(side_by_side(users.into_iter().map(move_one).collect())?.join("\n"))
}

/// Makes a repository next to this one, with the same setup. Nothing is published.
pub fn new(name: &str, description: &str) -> Result<String> {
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
         description = {description:?}\n\n[workspace]\nmembers = [\"tools\"]\n\n[dependencies]\n\n\
         [profile.release]\noverflow-checks = true\n"
    );
    let project = fs::read_to_string("spec/antt/antt-project.json")?.replace(&package(Path::new("."))?, name);
    let lib = format!(
        "-- {description}.\n\n--@doc README.md 10\n-- # {name}\n--\n-- {description}\n\n--@doc AGENTS.md 10\n\
         -- `cargo formal help` gives the tools for work on this repository, as JSON. Files that say \"Generated\" \
         come from the sources they name. After a change: `cargo formal ship MESSAGE`. Write tools in Rust.\n\n\
         --@doc CLAUDE.md 10\n-- @AGENTS.md\n"
    );
    let attacks = format!("attack README.md: edit a generated document\n- # {name}\n+ # not {name}\n");
    let alias = "[alias]\nformal = \"run --quiet --release --package tools --\"\n";
    let main = "fn main() -> std::process::ExitCode {\n    formal::main()\n}\n";
    for (path, text) in [
        ("Cargo.toml", toml.as_str()),
        (".cargo/config.toml", alias),
        ("src/lib.rs", &format!("//! {description}\n")),
        ("tools/Cargo.toml", TOOLS),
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
    let formal = ["formal", "gen"];
    output(Command::new("cargo").current_dir(&folder).env_remove("FORMAL_ROOT").args(formal))?;
    Ok(format!("{}\nnext: make {owner}/{name} on GitHub, then cargo formal ship MESSAGE", folder.display()))
}

/// The tools are a package of their own, so that tests of the code don't compile them.
const TOOLS: &str = "\
[package]
name = \"tools\"
version = \"0.1.0\"
edition = \"2024\"
publish = false

[[bin]]
name = \"formal\"
path = \"formal.rs\"

[dependencies]
formal = { git = \"https://github.com/kimjooyoon/formal\" }
";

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

#[cfg(test)]
mod tests {
    #[test]
    fn only_packages_from_git_have_commits() {
        let lock = "[[package]]\nname = \"a\"\nsource = \"registry+x#1\"\n[[package]]\nname = \"b\"\nsource = \"git+https://y?rev=2#3f\"\n";
        assert_eq!(super::commits(lock).into_iter().collect::<Vec<_>>(), [("b".to_string(), "3f".to_string())]);
    }

    #[test]
    fn an_error_is_said_once() {
        let errors = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: a\n --> x\nerror: c\n --> z";
        let said = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: c\n --> z";
        assert_eq!(super::once(errors), said);
    }
}
