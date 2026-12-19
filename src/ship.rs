//! From a change to a green CI: `test`, `ship` and `new`.
//!
//! What is shipped are packages of one family, each in its own repository, and in folders next to each other. A change
//! goes the whole way at once: every repository that uses changed code is tested with it before anything is pushed,
//! and then moved to it. (No code uses this tool: a repository gets a new one when it is shipped.) Those that don't use each other go side by side. Nothing
//! waits for a CI but `ci`.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use crate::{Result, attack, builds, check, digest, docs, git, near, output, record, rules, tracked};

/// Compiling with all optimizations takes longer than most tests. A repository whose tests compute a lot says so in its
/// `[profile.dev]`.
const TEST: [&str; 3] = ["test", "--config", "profile.dev.debug=false"];
const CLIPPY: [&str; 8] =
    ["clippy", "--target-dir", "target/clippy", "--release", "--all-targets", "--", "-D", "warnings"];

/// This package.
pub const TOOL: &str = env!("CARGO_PKG_NAME");

/// How many lines of what is wrong an agent gets: the first errors mostly cause the others.
const SHOWN: usize = 24;

/// Runs Cargo, and gives its time and what it compiled, or else what is wrong.
pub fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<String> {
    record::timed(args[0], folder, || run_cargo(folder, config, args))
}

fn run_cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<String> {
    let start = Instant::now();
    let output = crate::cargo(folder, config, args).output()?;
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    let mut compiled = Vec::new();
    let is_news = |line: &&str| {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or_default();
        if ["Compiling", "Checking"].contains(&first) {
            compiled.extend(words.next().map(str::to_string));
        }
        let usual = [
            "Compiling",
            "Checking",
            "Finished",
            "Running",
            "Updating",
            "Downloading",
            "Downloaded",
            "Locking",
            "Adding",
            "Blocking",
        ];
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
    let is_tool =
        |package: &str| ["formal", "tools"].iter().any(|tool| package.starts_with(&format!("\nname = \"{tool}\"\n")));
    hash(folder, &is_tool)
}

/// The same without the commits of other repositories: what it is when those are next to it.
pub fn own_code(folder: &Path) -> Result<String> {
    hash(folder, &|package| package.contains("\nsource = \"git+") || package.starts_with("\nname = \"tools\"\n"))
}

/// Leaves out some packages of `Cargo.lock`.
fn hash(folder: &Path, is_left_out: &dyn Fn(&str) -> bool) -> Result<String> {
    let mut state = vec![output(Command::new("rustc").current_dir(folder).arg("-vV"))?.into_bytes()];
    for file in tracked(folder)?.into_iter().filter(|file| is_code(file)) {
        let mut text = fs::read(folder.join(&file))?;
        if file == "Cargo.lock" {
            let lock = String::from_utf8(text)?;
            text = lock.split("[[package]]").filter(|package| !is_left_out(package)).collect::<String>().into();
        }
        state.extend([file.into_bytes(), text]);
    }
    Ok(digest(state))
}

/// Publishes this repository and these other ones, and moves all that use one of them to what is new. It doesn't wait
/// for the CI, so that whoever calls it can go on.
pub fn ship(message: &str, with: &[PathBuf]) -> Result<String> {
    if message.trim().is_empty() {
        return Err("say what changed: cargo formal ship MESSAGE".into());
    }
    let here = Path::new(".").canonicalize()?;
    let mut given = with.to_vec();
    given.push(here.clone());
    let waves = family(&given)?;
    let all: Vec<&PathBuf> = waves.iter().flatten().collect();
    for folder in all.iter().filter(|folder| !given.contains(folder)) {
        if !git(folder, &["status", "--short"])?.is_empty() {
            let next = "if it belongs to this, add the folder after the message";
            return Err(format!("{}: it has uncommitted work\nnext: {next}", folder.display()).into());
        }
    }
    let codes = || all.iter().map(|folder| own_code(folder)).collect::<Result<Vec<_>>>();
    let tested = codes()?;
    let mut works: Vec<Box<dyn FnOnce() -> Result<String> + Send>> = Vec::new();
    for folder in &all {
        // (nothing is put on top of what is broken, but what is given may be the repair)
        if !given.contains(folder) {
            works.push(Box::new(|| watch(folder)));
        }
        // (one alone is tested while it is checked)
        if all.len() > 1 {
            works.push(Box::new(|| near::test(folder, &all)));
        }
    }
    side_by_side(works)?;
    let mut shipped = BTreeMap::new();
    for wave in &waves {
        // What was tested next to the others is the same with their commits, unless somebody wrote meanwhile.
        let is_tested = all.len() > 1 && codes()? == tested;
        let push = |folder: &PathBuf| {
            let (folder, shipped) = (folder.clone(), &shipped);
            move || push_there(&folder, shipped, is_tested, message)
        };
        if let Err(error) = side_by_side(wave.iter().map(push).collect()) {
            let done: Vec<&String> = shipped.keys().collect();
            return Err(if done.is_empty() {
                error
            } else {
                format!("{error}\nbut these are pushed: {done:?}").into()
            });
        }
        for folder in wave {
            shipped.insert(package(folder)?, (folder.clone(), git(folder, &["rev-parse", "HEAD"])?));
        }
    }
    let names: Vec<&str> = shipped.keys().map(String::as_str).collect();
    Ok(format!("pushed {}\nnext: cargo formal ci, which waits for the CI", names.join(" ")))
}

/// Tests all that changed, here and next to this, and all that use it. Nothing is published.
pub fn local() -> Result<String> {
    let mut changed = Vec::new();
    for folder in around()? {
        if !git(&folder, &["status", "--short"])?.is_empty() {
            changed.push(folder);
        }
    }
    let all: Vec<PathBuf> = family(&changed)?.into_iter().flatten().collect();
    let near: Vec<&PathBuf> = all.iter().collect();
    let test = |folder: &PathBuf| Ok(format!("{} {}", package(folder)?, near::test(folder, &near)?));
    Ok(side_by_side(near.iter().map(|folder| || test(folder)).collect())?.join("\n"))
}

/// This repository and those next to it.
fn around() -> Result<Vec<PathBuf>> {
    let here = Path::new(".").canonicalize()?;
    let around = here.parent().ok_or("no folder around this one")?;
    let mut all: Vec<PathBuf> = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir()).collect();
    all.retain(|folder| folder.parent() == Some(around) && *folder != here);
    all.push(here);
    Ok(all)
}

/// Waits until the CI of the pushed commits has ended, here and in all repositories next to this one.
pub fn ci() -> Result<String> {
    Ok(side_by_side(around()?.iter().map(|folder| || watched(folder)).collect())?.join("\n"))
}

/// Settings for Git that take these commits from the folders where they were made.
fn from_here(command: &mut Command, shipped: &Shipped) -> Result<()> {
    command.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true").env("GIT_CONFIG_COUNT", shipped.len().to_string());
    for (at, (folder, _)) in shipped.values().enumerate() {
        let url = git(folder, &["remote", "get-url", "origin"])?;
        command.env(format!("GIT_CONFIG_KEY_{at}"), format!("url.{}.insteadOf", folder.join(".git").display()));
        command.env(format!("GIT_CONFIG_VALUE_{at}"), url.trim_end_matches(".git"));
    }
    Ok(())
}

/// What was pushed: the folder and the commit of each package.
type Shipped = BTreeMap<String, (PathBuf, String)>;

/// These repositories and all that use code that changed in them, in the order in which they have to be pushed.
fn family(given: &[PathBuf]) -> Result<Vec<Vec<PathBuf>>> {
    // (in a worktree, `.git` is a file; its main checkout is enough)
    let known = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir());
    let all: BTreeSet<PathBuf> = given.iter().cloned().chain(known).collect();
    let (mut addresses, mut locks) = (BTreeMap::new(), Vec::new());
    for folder in all {
        // (as committed: a build with a local copy of a repository takes its address out)
        let lock = git(&folder, &["show", "HEAD:Cargo.lock"]).unwrap_or_default();
        if let Ok(url) = git(&folder, &["remote", "get-url", "origin"]) {
            addresses.insert(url.trim_end_matches(".git").to_string(), folder.clone());
        }
        locks.push((folder, sources(&lock)));
    }
    let used = |lock: BTreeMap<String, (String, String)>| {
        lock.into_values().filter_map(|(address, _)| addresses.get(&address).cloned()).collect()
    };
    let mut uses: Uses = locks.into_iter().map(|(folder, lock)| (folder, used(lock))).collect();
    let mut changed = Vec::new();
    for folder in given {
        if package(folder)? != TOOL && has_new_code(folder)? {
            changed.push(folder);
        }
    }
    uses.retain(|folder, used| given.contains(folder) || changed.iter().any(|one| used.contains(*one)));
    waves(uses)
}

/// Is there code here that isn't on GitHub?
fn has_new_code(folder: &Path) -> Result<bool> {
    let base = format!("origin/{}", rules::BASE_BRANCH);
    git(folder, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let changed = git(folder, &["diff", "--name-only", &base])?;
    let new = git(folder, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(changed.lines().chain(new.lines()).any(is_code))
}

/// Can the tests depend on this file?
fn is_code(file: &str) -> bool {
    !["spec/", "tools/", ".github/"].iter().any(|other| file.starts_with(other)) && !file.ends_with(".md")
}

/// Which repositories each one uses, also through others.
type Uses = BTreeMap<PathBuf, BTreeSet<PathBuf>>;

/// What is in one wave only uses what is in those before.
fn waves(mut left: Uses) -> Result<Vec<Vec<PathBuf>>> {
    let mut waves = Vec::new();
    while !left.is_empty() {
        let is_free = |used: &BTreeSet<PathBuf>| !used.iter().any(|other| left.contains_key(other));
        let wave: Vec<PathBuf> = left.iter().filter(|(_, used)| is_free(used)).map(|(one, _)| one.clone()).collect();
        if wave.is_empty() {
            return Err(format!("these repositories use each other: {:?}", left.keys()).into());
        }
        left.retain(|folder, _| !wave.contains(folder));
        waves.push(wave);
    }
    Ok(waves)
}

/// Moves a repository to what is shipped already, and pushes it with its own version of this tool.
fn push_there(folder: &Path, shipped: &Shipped, is_tested: bool, message: &str) -> Result<String> {
    git(folder, &["pull", "-q", "--ff-only", "origin", rules::BASE_BRANCH])?;
    let commit = |(name, (_, commit)): (&String, &(PathBuf, String))| (name.clone(), commit.clone());
    let mut moved: BTreeMap<String, String> = shipped.iter().map(commit).collect();
    let used = sources(&fs::read_to_string(folder.join("Cargo.lock"))?);
    if let (Some((address, _)), None) = (used.get(TOOL), moved.get(TOOL)) {
        let newest = git(folder, &["ls-remote", address, &format!("refs/heads/{}", rules::BASE_BRANCH)])?;
        moved.extend(newest.split_whitespace().next().map(|commit| (TOOL.to_string(), commit.to_string())));
    }
    update(folder, &moved, shipped)?;
    if is_tested {
        fs::create_dir_all(folder.join("target"))?;
        fs::write(folder.join("target/tested"), code(folder)?)?;
    }
    // (if that version is this program, it needn't be built there)
    let here = sources(&fs::read_to_string("Cargo.lock")?).remove(TOOL).map(|(_, commit)| commit);
    let is_this = shipped.contains_key(TOOL) || here.is_some() && here.as_ref() == moved.get(TOOL);
    let (program, first) = if is_this { (std::env::current_exe()?, None) } else { ("cargo".into(), Some("formal")) };
    let mut push = Command::new(program);
    push.current_dir(folder).env_remove("FORMAL_ROOT").args(first).args(["ship", "--push", message]);
    let output = push.output()?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() {
        return Ok(said.trim().into());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    Err(format!("{}: {said}{errors}", folder.display()).trim().into())
}

fn watched(folder: &Path) -> Result<String> {
    let ci = watch(folder)?;
    record::record("ci", folder, ci.parse().ok());
    Ok(format!("ok: {} {}, CI {ci} s", package(folder)?, git(folder, &["rev-parse", "--short", "HEAD"])?))
}

/// The part of `ship` for this repository alone. It doesn't wait for the CI.
pub fn push(message: &str) -> Result<String> {
    prepare()?;
    let here = Path::new(".");
    git(here, &["add", "-A"])?;
    if git(here, &["diff", "--cached", "--quiet"]).is_err() {
        git(here, &["commit", "-q", "-m", message])?;
    }
    git(here, &["push", "-q", "origin", &format!("HEAD:{}", rules::BASE_BRANCH)])?;
    Ok("ok".into())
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

fn check_here() -> Result<String> {
    record::timed("check", Path::new("."), || check::check(false))
}

fn attack_here() -> Result<String> {
    record::timed("attack", Path::new("."), attack::attack)
}

/// Does all of these at once, and gives what came of them, or else every error.
pub fn side_by_side<T: Send, W: FnOnce() -> Result<T> + Send>(works: Vec<W>) -> Result<Vec<T>> {
    let results: Vec<_> = thread::scope(|scope| {
        let running: Vec<_> = works.into_iter().map(|work| scope.spawn(|| work().map_err(|e| e.to_string()))).collect();
        running.into_iter().map(|work| work.join().expect("no panic")).collect()
    });
    let errors: Vec<&str> = results.iter().filter_map(|result| result.as_ref().err().map(String::as_str)).collect();
    if errors.is_empty() { Ok(results.into_iter().flatten().collect()) } else { Err(errors.join("\n").into()) }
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

pub fn package(folder: &Path) -> Result<String> {
    let url = git(folder, &["remote", "get-url", "origin"])?;
    Ok(url.rsplit('/').next().unwrap_or_default().trim_end_matches(".git").to_string())
}

/// Moves packages in `Cargo.lock` to these commits, and no other ones. Cargo chooses anew for what the package uses, and
/// may go back to a commit that it fetched long ago.
fn update(folder: &Path, moved: &BTreeMap<String, String>, shipped: &Shipped) -> Result<()> {
    let lock = || Ok::<_, Box<dyn Error>>(commits(&fs::read_to_string(folder.join("Cargo.lock"))?));
    let mut wanted = lock()?;
    wanted.extend(moved.clone());
    for _ in 0..=wanted.len() {
        let now = lock()?;
        // (the moved ones first, since they are what changes the others)
        let wrong = |name: &&String| now.get(*name).is_some_and(|commit| *commit != wanted[*name]);
        let mut all = moved.keys().chain(wanted.keys());
        let Some(wrong) = all.find(wrong) else { return Ok(()) };
        record::timed("update", folder, || {
            let mut cargo = Command::new("cargo");
            from_here(&mut cargo, shipped)?;
            // (what was fetched is in Cargo's own copy then, also for the builds)
            output(cargo.current_dir(folder).args(["update", wrong, "--precise", &wanted[wrong]]))
        })?;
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
         -- `cargo formal find WORDS` finds code, tests, specs and plans, `show NAME` shows it, `impact NAME` what uses it, `help` all tools. Files that say \"Generated\" \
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
    use std::fs;

    use super::{code, own_code};
    use crate::git;

    #[test]
    fn what_was_tested_is_known_by_its_content() {
        let folder = std::env::temp_dir().join(format!("formal-code-{}", std::process::id()));
        _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        git(&folder, &["init", "-q"]).unwrap();
        let lock = |near: &str, far: &str, tool: &str| {
            let near = format!("[[package]]\nname = \"near\"\nsource = \"git+https://x/near#{near}\"\n\n");
            let far = format!("[[package]]\nname = \"far\"\nsource = \"registry+y\"\nchecksum = \"{far}\"\n\n");
            let tool = format!("[[package]]\nname = \"formal\"\nsource = \"git+https://x/formal#{tool}\"\n");
            fs::write(folder.join("Cargo.lock"), near + &far + &tool).unwrap();
            (code(&folder).unwrap(), own_code(&folder).unwrap())
        };
        let (all, own) = lock("1", "1", "1");
        assert_eq!(lock("1", "1", "2"), (all.clone(), own.clone()), "the tool changes nothing");
        let moved = lock("2", "1", "1");
        assert!(moved.0 != all && moved.1 == own, "the commit of a neighbour");
        let other = lock("1", "2", "1");
        assert!(other.0 != all && other.1 != own, "a package from elsewhere");
        lock("1", "1", "1");
        fs::write(folder.join("a.rs"), "new").unwrap();
        assert!(code(&folder).unwrap() != all && own_code(&folder).unwrap() != own, "code that isn't committed yet");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_is_used_is_shipped_first() {
        let uses = |list: &[(&str, &str)]| {
            let used = |used: &str| used.split_whitespace().map(Into::into).collect();
            super::waves(list.iter().map(|(one, others)| (one.into(), used(others))).collect())
        };
        let all = [
            ("wtn", "lines needs deals formal"),
            ("needs", "lines formal"),
            ("deals", "lines formal"),
            ("lines", "formal"),
        ];
        let order = uses(&all).unwrap();
        assert_eq!(
            order,
            [vec!["lines"], vec!["deals", "needs"], vec!["wtn"]]
                .map(|w| w.into_iter().map(Into::into).collect::<Vec<std::path::PathBuf>>())
        );
        assert!(uses(&[("a", "b"), ("b", "a")]).is_err());
        assert!(uses(&[]).unwrap().is_empty());
    }

    #[test]
    fn only_packages_from_git_have_commits() {
        let lock = "[[package]]\nname = \"a\"\nsource = \"registry+x#1\"\n[[package]]\nname = \"b\"\nsource = \"git+https://y?rev=2#3f\"\n";
        assert_eq!(super::commits(lock).into_iter().collect::<Vec<_>>(), [("b".to_string(), "3f".to_string())]);
    }

    #[test]
    fn every_error_is_told() {
        let works = |works: [std::result::Result<u8, &'static str>; 3]| {
            super::side_by_side(works.map(|work| move || Ok(work?)).into()).map_err(|error| error.to_string())
        };
        assert_eq!(works([Ok(1), Ok(2), Ok(3)]), Ok(vec![1, 2, 3]));
        assert_eq!(works([Err("a"), Ok(2), Err("b")]), Err("a\nb".into()));
    }

    #[test]
    fn an_error_is_said_once() {
        let errors = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: a\n --> x\nerror: c\n --> z";
        let said = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: c\n --> z";
        assert_eq!(super::once(errors), said);
    }
}
