use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use std::{
    fs::{self, File},
    iter,
};

use serde_json::{Value, json};

use crate::fault::{At, Fault, fault, text_of};
use crate::steady::{Versions, conflict, steady};
use crate::{
    Result, Scratch, attack, builds, check, digest, docs, git, is_kept, near, output, pin, record, remote, rules,
    tracked, worktree, write,
};

pub const TEST: [&str; 3] = ["test", "--config", "profile.dev.debug=false"];
const CLIPPY: [&str; 8] =
    ["clippy", "--target-dir", "target/clippy", "--release", "--all-targets", "--", "-D", "warnings"];

// The other system that the code has to work on, and its name.
const ELSEWHERE: (&str, &str) =
    if cfg!(target_os = "linux") { ("macos", "aarch64-apple-darwin") } else { ("linux", "x86_64-unknown-linux-gnu") };

pub const TOOL: &str = env!("CARGO_PKG_NAME");

const SHOWN: usize = 24;
const TRIES: usize = 2;

pub fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<Value> {
    record::timed(args[0], folder, || run_cargo(folder, config, args, SHOWN))
}

fn run_cargo(folder: &Path, config: &[String], args: &[&str], most: usize) -> Result<Value> {
    let start = Instant::now();
    let mut command = crate::cargo(folder, config, args);
    let _scratch = Scratch::new(folder, format!("{}-{}", args[0], std::process::id()), &mut command)?;
    let output = command.output()?;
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
        let is_fine = ["running ", "test result: ok"].iter().any(|start| line.starts_with(start))
            || line.starts_with("test ") && (line.ends_with("... ok") || line.contains(" ... ignored"));
        !usual.contains(&first) && !is_fine && !line.is_empty()
    };
    let news: Vec<&str> = text.lines().filter(is_news).collect();
    if output.status.success() {
        let seconds = start.elapsed().as_millis() as f64 / 1000.0;
        let mut said = json!({"cargo":args[0],"seconds":seconds});
        if !compiled.is_empty() {
            said["compiled"] = compiled.into();
        }
        return Ok(said);
    }
    let news = news[..news.len().min(most)].join("\n");
    Err(fault!("cargo", "argv": args, "folder": folder, "said": news))
}

pub fn test(folder: &Path, config: &[String]) -> Result<Value> {
    if !folder.join("src").exists() {
        return Ok(json!({"ok":true}));
    }
    let is_alone = !near::is_patched(config);
    let tested = folder.join("target/tested");
    if is_alone {
        if is_kept(&tested, || Ok(digest(code(folder)?))) {
            return Ok(json!({"ok":true}));
        }
        cargo(folder, &[], &["fmt", "--check"])?;
    }
    let work = || {
        let works: [Box<dyn FnOnce() -> Result<Vec<Value>> + Send>; 2] =
            [Box::new(|| lint(folder, config)), Box::new(|| Ok(vec![cargo(folder, config, &TEST)?]))];
        side_by_side(works.into()).map_err(once)
    };
    let (state, done) = steady(TRIES, || code(folder), work)?;
    if is_alone {
        fs::write(tested, digest(state))?;
    }
    Ok(json!({"ok":true,"ran":done.concat()}))
}

// What only the other system compiles is checked here too, where clippy already built the rest.
fn lint(folder: &Path, config: &[String]) -> Result<Vec<Value>> {
    let clippy = cargo(folder, config, &CLIPPY)?;
    Ok([Some(clippy), elsewhere(folder, config)?].into_iter().flatten().collect())
}

// All of `test` but the tests.
pub fn lint_alone(folder: &Path) -> Result<Value> {
    cargo(folder, &[], &["fmt", "--check"])?;
    Ok(json!({"ok":true,"ran":lint(folder, &[])?}))
}

fn elsewhere(folder: &Path, config: &[String]) -> Result<Option<Value>> {
    let (system, target) = ELSEWHERE;
    let mut libraries = Command::new("rustc");
    libraries.current_dir(folder).args(["--print", "target-libdir", "--target", target]);
    if !output(&mut libraries).is_ok_and(|path| Path::new(&path).is_dir()) {
        return Ok(None);
    }
    let args = ["check", "--target", target, "--target-dir", "target/clippy", "--release", "--tests"];
    // The reason stands after all that the build scripts of others say.
    match record::timed(system, folder, || run_cargo(folder, config, &args, usize::MAX)) {
        Ok(mut said) => {
            said["system"] = system.into();
            Ok(Some(said))
        }
        Err(fault) if fault.is("cargo") => judged(system, fault).map(Some),
        Err(fault) => Err(fault.with("system", system)),
    }
}

// The first error alone. C code needs a compiler for the other system, which says nothing about the Rust code.
fn judged(system: &str, fault: Fault) -> Result<Value> {
    let said = fault.said["said"].as_str().unwrap_or_default();
    if let Some(script) = said.lines().find(|line| line.contains("failed to run custom build command for")) {
        let package = script.split('`').nth(1).unwrap_or(script);
        return Ok(json!({"system":system,"not_checked":"builds_c","package":package}));
    }
    let is_error = |line: &&str| line.starts_with("error");
    let mut lines = said.lines().skip_while(|line| !is_error(line));
    let first = lines.next().unwrap_or(said);
    let rest = lines.take_while(|line| !is_error(line) && !line.starts_with("warning"));
    let first = iter::once(first).chain(rest).collect::<Vec<_>>().join("\n");
    let mut fault = fault.with("system", system);
    fault.said["said"] = first.into();
    Err(fault)
}

// What several calls of Cargo say of the same code: each error once.
fn once(mut fault: Fault) -> Fault {
    let mut seen = BTreeSet::new();
    for one in fault.said.get_mut("errors").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(said) = one["said"].as_str() else { continue };
        let mut is_new = true;
        let new = said.lines().filter(|line| {
            is_new = if line.starts_with("error") { seen.insert(line.to_string()) } else { is_new };
            is_new
        });
        one["said"] = new.collect::<Vec<_>>().join("\n").into();
    }
    fault
}

fn code(folder: &Path) -> Result<Versions> {
    let is_tool =
        |package: &str| ["formal", "tools"].iter().any(|tool| package.starts_with(&format!("\nname = \"{tool}\"\n")));
    versions(folder, &is_tool)
}

pub fn own_code(folder: &Path) -> Result<String> {
    hash(folder, &|package| package.contains("\nsource = \"git+") || package.starts_with("\nname = \"tools\"\n"))
}

fn hash(folder: &Path, is_left_out: &dyn Fn(&str) -> bool) -> Result<String> {
    Ok(digest(versions(folder, is_left_out)?))
}

fn versions(folder: &Path, is_left_out: &dyn Fn(&str) -> bool) -> Result<Versions> {
    thread::scope(|scope| {
        let compiler = scope.spawn(|| output(Command::new("rustc").current_dir(folder).arg("-vV")));
        let mut versions = Versions::new();
        for file in tracked(folder)?.into_iter().filter(|file| is_code(file)) {
            let mut text = fs::read(folder.join(&file))?;
            if file == "Cargo.lock" {
                let lock = String::from_utf8(text)?;
                text = lock.split("[[package]]").filter(|package| !is_left_out(package)).collect::<String>().into();
            }
            versions.insert(file, digest(text));
        }
        versions.insert("rustc -vV".into(), digest(compiler.join().expect("no panic")?));
        Ok(versions)
    })
}

pub fn ship(message: &str, with: &[PathBuf], is_by_ci: bool) -> Result<Value> {
    if message.trim().is_empty() {
        return Err(fault!("no_message").next(&["ship", "MESSAGE"]));
    }
    let here = Path::new(".").canonicalize()?;
    let mut given = with.to_vec();
    given.push(here.clone());
    let (waves, _held) = held(&given)?;
    let all = waves.concat();
    let mut changed = BTreeMap::new();
    for folder in &all {
        let paths = uncommitted(folder)?;
        if !paths.is_empty() && !given.contains(folder) {
            // If it belongs to this change.
            let next = ["ship", message, &folder.display().to_string()];
            return Err(fault!("uncommitted", "folder": folder, "files": paths).next(&next));
        }
        changed.insert(folder.clone(), paths);
    }
    let (written, mut shipped) = (Mutex::default(), BTreeMap::new());
    let done = ship_all(message, &given, is_by_ci, &waves, &written, &mut shipped);
    let done = done.map_err(|error| {
        put_back(&changed, &written.lock().expect("no panic"), &shipped);
        let done: Vec<&String> = shipped.keys().collect();
        if done.is_empty() { error } else { error.with("pushed", done) }
    });
    done.map(|()| {
        let names: Vec<&String> = shipped.keys().collect();
        json!({"pushed":names,"_links":{"next":{"argv":["cargo","formal","ci"]}}})
    })
}

fn ship_all(
    message: &str,
    given: &[PathBuf],
    is_by_ci: bool,
    waves: &[Vec<PathBuf>],
    written: &Mutex<Written>,
    shipped: &mut Shipped,
) -> Result<()> {
    let all = waves.concat();
    let tool = Tool::next(&all)?;
    side_by_side(all.iter().map(|folder| || ready(folder, &tool, written)).collect())?;
    let codes = || all.iter().map(|folder| own_code(folder)).collect::<Result<Vec<_>>>();
    let tested = codes()?;
    // What the CI has judged isn't tested here again.
    let judged = if is_by_ci { Some(remote::judged(&all)?) } else { None };
    let mut works: Vec<Box<dyn FnOnce() -> Result<()> + Send>> = Vec::new();
    for folder in all.iter().filter(|_| judged.is_none()) {
        if !given.contains(folder) {
            works.push(Box::new(|| watch(folder).map(drop)));
        }
        if all.len() > 1 {
            works.push(Box::new(|| near::test(folder, &all).map(drop)));
        }
    }
    side_by_side(works)?;
    for wave in waves {
        let is_same = codes()? == tested;
        if judged.is_some() && !is_same {
            return Err(fault!("changed_since_ci").next(&["ci", "--work"]));
        }
        let is_tested = is_same && (all.len() > 1 || judged.is_some());
        let push = |folder: &PathBuf| {
            let (folder, shipped, tool, judged) = (folder.clone(), &*shipped, &tool, judged.as_ref());
            move || push_there(&folder, shipped, tool, judged, is_tested, message)
        };
        side_by_side(wave.iter().map(push).collect())?;
        for folder in wave {
            shipped.insert(package(folder)?, (folder.clone(), git(folder, &["rev-parse", "HEAD"])?));
        }
    }
    Ok(())
}

pub fn uncommitted(folder: &Path) -> Result<Vec<String>> {
    let said = git(folder, &["status", "--porcelain", "--no-renames", "--untracked-files=all", "-z"])?;
    Ok(said.split('\0').filter_map(|line| line.get(3..)).map(str::to_string).collect())
}

// What a ship has written itself in each folder.
type Written = BTreeMap<PathBuf, BTreeSet<String>>;

// Nobody else can ship where a failed one leaves a changed file. What was changed before stays as it is.
fn put_back(before: &BTreeMap<PathBuf, Vec<String>>, written: &Written, shipped: &Shipped) {
    for (folder, paths) in written {
        if shipped.values().any(|(pushed, _)| pushed == folder) {
            continue;
        }
        let is_mine = |path: &&String| !before[folder].iter().any(|changed| Path::new(changed).starts_with(path));
        for path in paths.iter().filter(is_mine) {
            _ = git(folder, &["checkout", "-q", "HEAD", "--", path]);
        }
    }
}

// The tool that all will use after this ship: the one shipped with them, else the newest that is published.
struct Tool {
    built: Option<PathBuf>,
    commit: Option<String>,
}

impl Tool {
    fn next(all: &[PathBuf]) -> Result<Tool> {
        for folder in all {
            if package(folder)? == TOOL {
                output(Command::new("cargo").current_dir(folder).args(["build", "--quiet", "--release"]))?;
                let built = folder.join("target/release").join(TOOL).canonicalize()?;
                return Ok(Tool { built: Some(built), commit: None });
            }
        }
        for folder in all {
            if let Some((address, _)) = sources(&text_of(folder.join("Cargo.lock"))?).get(TOOL) {
                let newest = git(folder, &["ls-remote", address, &format!("refs/heads/{}", rules::BASE_BRANCH)])?;
                let commit = newest.split_whitespace().next().map(str::to_string);
                return Ok(Tool { built: None, commit });
            }
        }
        Ok(Tool { built: None, commit: None })
    }

    fn moved(&self) -> BTreeMap<String, String> {
        self.commit.iter().map(|commit| (TOOL.to_string(), commit.clone())).collect()
    }

    fn call(&self, folder: &Path, args: &[&str]) -> Result<String> {
        // Cargo builds the one that the lock names.
        let (program, first) = match &self.built {
            Some(built) => (built.as_path(), None),
            None => (Path::new("cargo"), Some(TOOL)),
        };
        let mut call = Command::new(program);
        let output = call.current_dir(folder).env_remove("FORMAL_ROOT").args(first).args(args).output()?;
        let said = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            return Ok(said.trim().into());
        }
        let errors = String::from_utf8_lossy(&output.stderr);
        Err(Fault::read(&format!("{said}{errors}")).with("folder", folder))
    }
}

// The documents are written and judged by the tool that the lock will name, before anything is pushed.
fn ready(folder: &Path, tool: &Tool, written: &Mutex<Written>) -> Result<()> {
    let note = |paths: Vec<String>| {
        written.lock().expect("no panic").entry(folder.to_path_buf()).or_default().extend(paths);
    };
    with_origin(folder, &["pull", "-q", "--ff-only", "origin", rules::BASE_BRANCH])?;
    note(vec!["Cargo.lock".into(), pin::WORKFLOWS.into()]);
    update(folder, &tool.moved(), &Shipped::new())?;
    let said = tool.call(folder, &["gen"]).and_then(|said| {
        note(written_by(&said));
        tool.call(folder, &["check"])
    });
    // Not the tool that runs here, but the one that Cargo.lock names from now on.
    said.at("refused_by", tool.commit.as_deref().unwrap_or(TOOL))?;
    Ok(())
}

// What `gen` has written. An older tool than this one says it in lines.
fn written_by(said: &str) -> Vec<String> {
    match serde_json::from_str::<Value>(said) {
        Ok(said) => said["wrote"].as_array().into_iter().flatten().filter_map(Value::as_str).map(Into::into).collect(),
        Err(_) => said.lines().filter_map(|line| line.strip_prefix("wrote ")).map(Into::into).collect(),
    }
}

// Only one at a time changes a folder; the others wait.
fn held(given: &[PathBuf]) -> Result<(Vec<Vec<PathBuf>>, Vec<File>)> {
    loop {
        let waves = family(given)?;
        let mut all = waves.concat();
        all.sort();
        let start = Instant::now();
        let hold = |folder: &PathBuf| wait_for(&folder.join("target/ship.lock"), "ship");
        let held = all.iter().map(hold).collect::<Result<Vec<_>>>()?;
        // What was shipped meanwhile may have other users.
        if start.elapsed() < LOOK || family(given)? == waves {
            return Ok((waves, held));
        }
    }
}

const LOOK: Duration = Duration::from_millis(100);

pub fn wait_for(path: &Path, what: &str) -> Result<File> {
    fs::create_dir_all(path.parent().ok_or(fault!("no_folder"))?)?;
    let file = File::options().append(true).create(true).open(path)?;
    let start = Instant::now();
    while let Err(error) = file.try_lock() {
        if let fs::TryLockError::Error(error) = error {
            return Err(error).at("file", path);
        }
        if start.elapsed().as_secs() >= rules::WAIT_SECONDS {
            return Err(fault!("busy", "with": what, "lock": path, "seconds": rules::WAIT_SECONDS));
        }
        sleep(LOOK.min(start.elapsed() / 4 + Duration::from_millis(1)));
    }
    Ok(file)
}

// Two at once can't move the same branch of origin.
pub fn with_origin(folder: &Path, args: &[&str]) -> Result<String> {
    let common = git(folder, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let _held = wait_for(&Path::new(&common).join("formal.lock"), "git")?;
    git(folder, args)
}

pub fn local() -> Result<Value> {
    let mut changed = Vec::new();
    for folder in around()? {
        // Without the branch of origin nothing is known to be published.
        let ahead = git(&folder, &["rev-list", "-1", &format!("origin/{}..HEAD", rules::BASE_BRANCH)]);
        if !git(&folder, &["status", "--short"])?.is_empty() || ahead.map_or(true, |commit| !commit.is_empty()) {
            changed.push(folder);
        }
    }
    let all = if changed.is_empty() { Vec::new() } else { family(&changed)?.concat() };
    let test = |folder: &PathBuf| -> Result<Value> {
        let (repo, mut said) = (package(folder)?, near::test(folder, &all)?);
        Ok(json!({"repo":repo,"ran":said["ran"].take()}))
    };
    // Those with something unpublished, and their users.
    Ok(json!({"ok":true,"unpublished":side_by_side(all.iter().map(|folder| || test(folder)).collect())?}))
}

pub fn around() -> Result<Vec<PathBuf>> {
    let here = Path::new(".").canonicalize()?;
    let around = here.parent().ok_or(fault!("no_folder"))?;
    let mut all: Vec<PathBuf> = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir()).collect();
    all.retain(|folder| folder.parent() == Some(around) && *folder != here);
    all.push(here);
    Ok(all)
}

pub fn ci() -> Result<Value> {
    Ok(json!({"passed":true,"repos":side_by_side(around()?.iter().map(|folder| || watched(folder)).collect())?}))
}

fn from_here(command: &mut Command, shipped: &Shipped) -> Result<()> {
    command.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true").env("GIT_CONFIG_COUNT", shipped.len().to_string());
    for (at, (folder, _)) in shipped.values().enumerate() {
        command.env(format!("GIT_CONFIG_KEY_{at}"), format!("url.{}.insteadOf", folder.join(".git").display()));
        command.env(format!("GIT_CONFIG_VALUE_{at}"), address(folder)?);
    }
    Ok(())
}

type Shipped = BTreeMap<String, (PathBuf, String)>;

fn preferred(given: &[PathBuf], folders: &mut BTreeMap<PathBuf, String>) {
    let rank = |folder: &PathBuf| {
        if given.contains(folder) {
            0
        } else if given.iter().any(|root| root.parent() == folder.parent()) {
            1
        } else {
            2
        }
    };
    let mut best = BTreeMap::new();
    for (folder, remote) in &*folders {
        let here = rank(folder);
        let found = best.entry(remote.clone()).or_insert(here);
        *found = here.min(*found);
    }
    folders.retain(|folder, remote| rank(folder) == best[remote]);
}

fn family(given: &[PathBuf]) -> Result<Vec<Vec<PathBuf>>> {
    let known = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir());
    let mut folders = BTreeMap::new();
    for folder in known {
        if let Ok(remote) = address(&folder)
            && github_name(&remote).is_some()
        {
            folders.insert(folder, remote);
        }
    }
    for folder in given {
        folders.insert(folder.clone(), address(folder)?);
    }
    preferred(given, &mut folders);
    let (mut addresses, mut locks) = (BTreeMap::new(), Vec::new());
    for (folder, remote) in &folders {
        let lock = git(folder, &["show", "HEAD:Cargo.lock"]).unwrap_or_default();
        addresses.insert(remote.as_str(), folder);
        locks.push((folder.clone(), sources(&lock)));
    }
    let used = |lock: BTreeMap<String, (String, String)>| {
        lock.into_values().filter_map(|(address, _)| addresses.get(address.as_str()).copied().cloned()).collect()
    };
    let mut uses: Uses = locks.into_iter().map(|(folder, lock)| (folder, used(lock))).collect();
    let mut changed = Vec::new();
    for folder in given {
        if package(folder)? != TOOL && has_new_code(folder)? {
            changed.push(folder);
        }
    }
    uses.retain(|folder, used| given.contains(folder) || changed.iter().any(|one| used.contains(*one)));
    let mut unique = BTreeMap::new();
    for folder in uses.keys() {
        if let Some(other) = unique.insert(&folders[folder], folder) {
            return Err(fault!("ambiguous_checkout", "folders": [other, folder]));
        }
    }
    waves(uses)
}

fn has_new_code(folder: &Path) -> Result<bool> {
    let base = format!("origin/{}", rules::BASE_BRANCH);
    with_origin(folder, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let changed = git(folder, &["diff", "--name-only", &base])?;
    let new = git(folder, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(changed.lines().chain(new.lines()).any(is_code))
}

fn is_code(file: &str) -> bool {
    !["spec/", "tools/", ".github/"].iter().any(|other| file.starts_with(other)) && !file.ends_with(".md")
}

pub type Uses = BTreeMap<PathBuf, BTreeSet<PathBuf>>;

pub fn waves(mut left: Uses) -> Result<Vec<Vec<PathBuf>>> {
    let mut waves = Vec::new();
    while !left.is_empty() {
        let is_free = |used: &BTreeSet<PathBuf>| !used.iter().any(|other| left.contains_key(other));
        let wave: Vec<PathBuf> = left.iter().filter(|(_, used)| is_free(used)).map(|(one, _)| one.clone()).collect();
        if wave.is_empty() {
            return Err(fault!("cycle", "repos": left.keys().collect::<Vec<_>>()));
        }
        left.retain(|folder, _| !wave.contains(folder));
        waves.push(wave);
    }
    Ok(waves)
}

fn push_there(
    folder: &Path,
    shipped: &Shipped,
    tool: &Tool,
    judged: Option<&remote::Judged>,
    is_tested: bool,
    message: &str,
) -> Result<String> {
    with_origin(folder, &["pull", "-q", "--ff-only", "origin", rules::BASE_BRANCH])?;
    let commit = |(name, (_, commit)): (&String, &(PathBuf, String))| (name.clone(), commit.clone());
    let mut moved = tool.moved();
    moved.extend(shipped.iter().map(commit));
    update(folder, &moved, shipped)?;
    if let Some(judged) = judged {
        judged.holds(folder)?;
    }
    if is_tested {
        write(&folder.join("target/tested"), digest(code(folder)?))?;
    }
    // From here on only the tool of the lock decides.
    Tool { built: None, commit: None }.call(folder, &["ship", "--push", message])
}

fn watched(folder: &Path) -> Result<Value> {
    let seconds = watch(folder)?;
    let commit = git(folder, &["rev-parse", "--short", "HEAD"])?;
    Ok(json!({"repo":package(folder)?,"commit":commit,"seconds":seconds}))
}

pub fn push(message: &str) -> Result<Value> {
    let here = Path::new(".");
    with_origin(here, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let base = format!("origin/{}", rules::BASE_BRANCH);
    if git(here, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_err() {
        return Err(fault!("behind", "base": base).then(&["git", "rebase", &base]));
    }
    docs::generate()?;
    pin::pin(here)?;
    cargo(here, &[], &["fmt"])?;
    let checked = tree()?;
    let works: [fn() -> Result<Value>; 3] = [
        || record::timed("check", Path::new("."), || check::check(false)),
        || record::timed("attack", Path::new("."), attack::attack),
        || test(Path::new("."), &[]),
    ];
    side_by_side(works.into())?;
    let is_checked = |now: &str| -> Result<()> {
        let paths = git(here, &["diff-tree", "-r", "--name-only", &checked, now])?;
        let paths: Vec<String> = paths.lines().map(str::to_string).collect();
        if paths.is_empty() { Ok(()) } else { Err(conflict(&paths)) }
    };
    is_checked(&tree()?)?;
    git(here, &["add", "-A"])?;
    is_checked(&git(here, &["write-tree"])?)?;
    if git(here, &["diff", "--cached", "--quiet"]).is_err() {
        git(here, &["commit", "-q", "-m", message])?;
    }
    with_origin(here, &["push", "-q", "origin", &format!("HEAD:{}", rules::BASE_BRANCH)])?;
    Ok(json!({"ok":true}))
}

// All that would be committed now, without a change to what others have staged.
fn tree() -> Result<String> {
    let index = Path::new("target").canonicalize()?.join(format!("index-{}", std::process::id()));
    let staged = git(Path::new("."), &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    fs::copy(staged, &index)?;
    let git = |args: &[&str]| output(Command::new("git").env("GIT_INDEX_FILE", &index).args(args));
    let tree = git(&["add", "-A"]).and_then(|_| git(&["write-tree"]));
    fs::remove_file(index)?;
    tree
}

pub fn side_by_side<T: Send, W: FnOnce() -> Result<T> + Send>(works: Vec<W>) -> Result<Vec<T>> {
    let results: Vec<_> = thread::scope(|scope| {
        let running: Vec<_> = works.into_iter().map(|work| scope.spawn(work)).collect();
        running.into_iter().map(|work| work.join().expect("no panic")).collect()
    });
    let faults: Vec<Fault> = results.iter().filter_map(|result| result.as_ref().err().cloned()).collect();
    if faults.is_empty() { Ok(results.into_iter().flatten().collect()) } else { Err(Fault::all(faults)) }
}

pub fn in_turns<T: Send>(count: usize, at_once: usize, work: &(dyn Fn(usize) -> Result<T> + Sync)) -> Result<Vec<T>> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mine = iter::repeat_with(|| next.fetch_add(1, Relaxed)).take_while(|number| *number < count);
        mine.map(|number| Ok((number, work(number)?))).collect::<Result<Vec<_>>>()
    };
    let done: BTreeMap<usize, T> = side_by_side(vec![&worker; at_once])?.into_iter().flatten().collect();
    Ok(done.into_values().collect())
}

pub fn github_name(url: &str) -> Option<&str> {
    let name = url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("git@github.com:"))?;
    let (owner, repo) = name.split_once('/')?;
    let valid = |part: &str| !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
    (valid(owner) && valid(repo)).then_some(name)
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Run {
    id: u64,
    workflow: String,
    status: String,
    conclusion: String,
    seconds: u64,
}

impl Run {
    fn failed(&self) -> bool {
        self.status == "completed" && !matches!(self.conclusion.as_str(), "success" | "skipped")
    }
}

fn state(runs: &[Run]) -> &'static str {
    if runs.is_empty() {
        "missing"
    } else if runs.iter().any(Run::failed) {
        "failed"
    } else if runs.iter().any(|run| run.status != "completed") {
        "pending"
    } else {
        "passed"
    }
}

pub struct Ci {
    pub repo: String,
    pub head: String,
    token: Option<String>,
}

impl Ci {
    pub fn new(folder: &Path) -> Result<Self> {
        let url = address(folder)?;
        let repo = github_name(&url).ok_or(fault!("not_on_github", "origin": url))?;
        Ok(Self::at(repo, git(folder, &["rev-parse", "HEAD"])?))
    }

    pub fn at(repo: &str, head: String) -> Self {
        let owner = repo.split('/').next().unwrap_or_default();
        let token = output(Command::new("gh").args(["auth", "token", "-u", owner])).ok();
        Self { repo: repo.into(), head, token }
    }

    pub fn gh(&self, args: &[&str]) -> Result<String> {
        let mut command = Command::new("gh");
        if let Some(token) = &self.token {
            command.env("GH_TOKEN", token);
        }
        command.args(args);
        if args[0] == "run" {
            command.args(["-R", &self.repo]);
        }
        output(&mut command)
    }

    fn runs(&self) -> Result<Vec<Run>> {
        const ROW: &str = r#"map({id:.databaseId,workflow:.workflowName,status,conclusion,
            seconds:(try ((.updatedAt|fromdate)-(.startedAt|fromdate)) catch 0)})"#;
        const FIELDS: &str = "status,conclusion,databaseId,workflowName,startedAt,updatedAt";
        let json = self.gh(&["run", "list", "--commit", &self.head, "--json", FIELDS, "--jq", ROW])?;
        Ok(serde_json::from_str(&json)?)
    }

    fn failure(&self, run: &Run) -> serde_json::Value {
        failure(&self.repo, run, &|args| self.gh(args))
    }

    fn snapshot(&self) -> Result<serde_json::Value> {
        let runs = self.runs()?;
        let failures = runs.iter().filter(|r| r.failed()).map(|r| self.failure(r)).collect::<Vec<_>>();
        Ok(serde_json::json!({"repo":self.repo,"head":self.head,"state":state(&runs),"runs":runs,"failures":failures}))
    }
}

fn failure(repo: &str, run: &Run, gh: &dyn Fn(&[&str]) -> Result<String>) -> serde_json::Value {
    let url = format!("https://github.com/{repo}/actions/runs/{}", run.id);
    let mut detail = serde_json::json!({"workflow":run.workflow,"conclusion":run.conclusion,"url":url});
    let jobs = gh(&[
        "run",
        "view",
        &run.id.to_string(),
        "--json",
        "jobs",
        "--jq",
        r#"[.jobs[]|select(.conclusion!="success" and .conclusion!="skipped")|{id:.databaseId,name,conclusion,url}]"#,
    ]);
    if let Some(mut jobs) = jobs.ok().and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok()) {
        for job in jobs.iter_mut().take(3) {
            if let Some(id) = job["id"].as_u64()
                && let Ok(notes) = gh(&[
                    "api",
                    &format!("repos/{repo}/check-runs/{id}/annotations"),
                    "--jq",
                    r#"[.[:3][]|.message[:300]]"#,
                ])
                && let Ok(messages) = serde_json::from_str(&notes)
            {
                job["annotations"] = messages;
            }
        }
        detail["jobs"] = jobs.into();
    }
    detail
}

pub fn ci_once() -> Result<Value> {
    let report = |folder: &PathBuf| -> Result<Value> {
        let name = folder.file_name().and_then(|s| s.to_str());
        let unknown = |fault: Fault| fault.with("repo", name).with("state", "unknown").said;
        Ok(Ci::new(folder).and_then(|ci| ci.snapshot()).unwrap_or_else(unknown))
    };
    let repos = side_by_side(around()?.iter().map(|folder| || report(folder)).collect())?;
    Ok(json!({"repos":repos,"_links":{"wait":{"argv":["cargo","formal","ci"]}}}))
}

fn watch(folder: &Path) -> Result<u64> {
    let head = git(folder, &["rev-parse", "HEAD"])?;
    let passed = folder.join("target/ci");
    let known = fs::read_to_string(&passed).unwrap_or_default();
    if let Some(seconds) = known.strip_prefix(&head).and_then(|seconds| seconds.trim().parse().ok()) {
        return Ok(seconds);
    }
    let pushed = ["for-each-ref", "--count=1", "--contains", &head, "refs/remotes/origin"];
    if git(folder, &pushed)?.is_empty() {
        return Err(fault!("not_pushed", "repo": package(folder)?, "commit": &head[..7]));
    }
    let seconds = wait(&Ci::new(folder)?)?;
    record::record("run", folder, Some(seconds as f32));
    write(&passed, format!("{head} {seconds}"))?;
    Ok(seconds)
}

fn wait(ci: &Ci) -> Result<u64> {
    let mut quiet = 0;
    for _ in 0..300 {
        let runs = ci.runs()?;
        quiet = if runs.iter().all(|r| r.status == "completed") { quiet + 1 } else { 0 };
        if quiet >= if runs.is_empty() { 20 } else { 2 } {
            if runs.is_empty() {
                return Err(fault!("no_ci", "repo": ci.repo, "commit": ci.head));
            }
            let Some(failed) = runs.iter().find(|r| r.failed()) else {
                return Ok(runs.iter().map(|r| r.seconds).max().unwrap_or_default());
            };
            let log = ci.gh(&["run", "view", &failed.id.to_string(), "--log-failed"]).unwrap_or_default();
            let lines: Vec<&str> = log.lines().map(|line| line.rsplit('\t').next().unwrap_or(line)).collect();
            let log = lines[lines.len().saturating_sub(40)..].join("\n");
            return Err(
                fault!("ci_failed", "repo": ci.repo, "commit": ci.head, "run": ci.failure(failed), "said": log),
            );
        }
        sleep(Duration::from_secs(3));
    }
    Err(fault!("ci_still_runs", "repo": ci.repo, "commit": ci.head, "minutes": 15).next(&["ci"]))
}

fn address(folder: &Path) -> Result<String> {
    Ok(git(folder, &["config", "--get", "remote.origin.url"])?.trim_end_matches(".git").to_string())
}

pub fn package(folder: &Path) -> Result<String> {
    Ok(address(folder)?.rsplit('/').next().unwrap_or_default().to_string())
}

fn update(folder: &Path, moved: &BTreeMap<String, String>, shipped: &Shipped) -> Result<()> {
    let lock = || -> Result<BTreeMap<String, String>> {
        let all = sources(&text_of(folder.join("Cargo.lock"))?);
        Ok(all.into_iter().map(|(name, (_, commit))| (name, commit)).collect())
    };
    let mut wanted = lock()?;
    wanted.extend(moved.clone());
    for _ in 0..=wanted.len() {
        let now = lock()?;
        let wrong = |name: &&String| now.get(*name).is_some_and(|commit| *commit != wanted[*name]);
        let mut all = moved.keys().chain(wanted.keys());
        let Some(wrong) = all.find(wrong) else { return Ok(()) };
        record::timed("update", folder, || {
            let mut cargo = Command::new("cargo");
            from_here(&mut cargo, shipped)?;
            output(cargo.current_dir(folder).args(["update", wrong, "--precise", &wanted[wrong]]))
        })?;
    }
    Err(fault!("lock_moves", "folder": folder))
}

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

pub fn new(name: &str, description: &str) -> Result<Value> {
    worktree::check_name(name)?;
    let folder = Path::new("..").canonicalize()?.join(name);
    if folder.exists() {
        return Err(fault!("exists", "folder": folder));
    }
    let url = address(Path::new("."))?;
    let (owner, _) = url.rsplit_once('/').ok_or(fault!("no_owner", "origin": url))?;
    let toml = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\
         description = {description:?}\n\n[workspace]\nmembers = [\"tools\"]\n\n[dependencies]\n\n\
         [profile.release]\noverflow-checks = true\n"
    );
    let project = text_of("spec/antt/antt-project.json")?.replace(&package(Path::new("."))?, name);
    let nodes = serde_json::json!([{"id":"lib","out":["library"],"src":["src/lib.rs"]}]);
    let graph = serde_json::json!({"repo":name,"roots":["lib"],"nodes":nodes});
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
        ("spec/antt/src/Lib.antt", &format!("-- {description}.\n")),
        ("spec/graph.json", &graph.to_string()),
        ("spec/attacks.txt", &attacks),
        ("rustfmt.toml", include_str!("../rustfmt.toml")),
        (".gitignore", include_str!("../.gitignore")),
        (".github/workflows/check.yml", &workflow()),
    ] {
        write(&folder.join(path), text)?;
    }
    git(&folder, &["init", "-q", "-b", rules::BASE_BRANCH])?;
    let settings = git(Path::new("."), &["config", "--local", "--get-regexp", "^(user|credential)\\."])?;
    for (key, value) in settings.lines().map(|line| line.split_once(' ').unwrap_or((line, ""))) {
        git(&folder, &["config", "--local", "--add", key, value])?;
    }
    git(&folder, &["remote", "add", "origin", &format!("{owner}/{name}")])?;
    let formal = ["formal", "gen"];
    output(Command::new("cargo").current_dir(&folder).env_remove("FORMAL_ROOT").args(formal))?;
    pin::pin(&folder)?;
    // It has to be made on GitHub first.
    Ok(json!({"folder":folder,"origin":format!("{owner}/{name}"),
        "_links":{"next":{"argv":["cargo","formal","ship","MESSAGE"]}}}))
}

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

fn workflow() -> String {
    include_str!("../.github/workflows/check.yml").replace("uses: ./\n", "uses: kimjooyoon/formal@main\n")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::{Run, code, failure, own_code, state};
    use crate::fault::{Fault, fault};
    use crate::git;

    #[test]
    fn a_sibling_consumer_beats_scratch_copies_unless_explicit() {
        use std::collections::BTreeMap;
        use std::path::PathBuf;

        let inputs = [
            ("live/lines", "a/lines"),
            ("live/needs", "a/needs"),
            ("early/needs", "a/needs"),
            ("live/copy/deals", "a/deals"),
            ("live/deals", "a/deals"),
            ("z/needs", "a/needs"),
            ("z/deals", "b/deals"),
            ("outside/other", "a/other"),
        ];
        let selected = |extra: &[&str]| {
            let mut folders: BTreeMap<_, _> = inputs.iter().map(|(p, r)| (PathBuf::from(p), r.to_string())).collect();
            let given =
                std::iter::once("live/lines").chain(extra.iter().copied()).map(PathBuf::from).collect::<Vec<_>>();
            super::preferred(&given, &mut folders);
            folders.into_keys().collect::<Vec<_>>()
        };
        assert_eq!(
            selected(&[]),
            ["live/deals", "live/lines", "live/needs", "outside/other", "z/deals"].map(PathBuf::from)
        );
        assert_eq!(
            selected(&["early/needs"]),
            ["early/needs", "live/deals", "live/lines", "outside/other", "z/deals"].map(PathBuf::from)
        );
    }

    #[test]
    fn generated_checks_pin_external_actions_and_drop_checkout_credentials() {
        let check = super::workflow();
        assert_eq!(check.matches("uses: kimjooyoon/formal@main").count(), check.matches("runs-on: ").count());
        assert!(!check.contains("uses: ./"));
        assert!(check.contains("contents: read"));
        let checkouts = |text: &str| {
            let revs = text.split("uses: actions/checkout@").skip(1).map(|rest| {
                let (rev, options) = rest.split_once('\n').unwrap();
                assert!(options.starts_with("        with:\n          persist-credentials: false\n"));
                assert!(rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()));
                rev.to_owned()
            });
            let revs: Vec<String> = revs.collect();
            assert_eq!(revs.len(), text.matches("runs-on: ").count(), "each job has its own");
            revs
        };
        let revs = checkouts(&check);
        for text in [include_str!("../.github/workflows/tool.yml"), include_str!("../.github/workflows/provers.yml")] {
            assert!(checkouts(text).iter().chain(&revs).all(|rev| *rev == revs[0]));
        }
    }

    #[test]
    fn only_github_remotes_identify_ci_repositories() {
        for url in ["https://github.com/owner/repo", "git@github.com:owner/repo"] {
            assert_eq!(super::github_name(url), Some("owner/repo"));
        }
        for url in
            ["/tmp/owner/repo", "../repo", "file:///tmp/repo", "https://github.com//repo", "https://github.com/o/r/x"]
        {
            assert_eq!(super::github_name(url), None);
        }
    }

    #[test]
    fn what_was_tested_is_known_by_its_content() {
        let folder = crate::tests::folder("code");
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
        let before = code(&folder).unwrap();
        let file = folder.join("한글\nfile.rs");
        fs::write(&file, "new").unwrap();
        let added = code(&folder).unwrap();
        assert_ne!(added, before);
        git(&folder, &["add", "."]).unwrap();
        assert_eq!(code(&folder).unwrap(), added);
        fs::write(&file, "edited").unwrap();
        assert_ne!(code(&folder).unwrap(), added);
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
        let found = super::sources(lock).into_iter().collect::<Vec<_>>();
        assert_eq!(found, [("b".to_string(), ("https://y?rev=2".to_string(), "3f".to_string()))]);
    }

    #[test]
    fn every_error_is_told() {
        let works = |works: [std::result::Result<u8, &'static str>; 3]| {
            super::side_by_side(works.map(|work| move || Ok(work?)).into())
        };
        assert_eq!(works([Ok(1), Ok(2), Ok(3)]), Ok(vec![1, 2, 3]));
        assert_eq!(works([Err("a"), Ok(2), Err("b")]), Err(Fault::all(vec!["a".into(), "b".into()])));
        assert_eq!(works([Err("a"), Ok(2), Err("a")]), Err("a".into()));
    }

    #[test]
    fn an_older_tool_says_in_lines_what_it_wrote() {
        for said in ["wrote AGENTS.md\nwrote a b.md", r#"{"wrote":["AGENTS.md","a b.md"]}"#] {
            assert_eq!(super::written_by(said), ["AGENTS.md", "a b.md"]);
        }
        assert!(super::written_by("").is_empty() && super::written_by(r#"{"wrote":[]}"#).is_empty());
    }

    #[test]
    fn only_the_first_error_for_the_other_system_is_said() {
        let judged = |said: &str| super::judged("linux", fault!("cargo", "said": said));
        let first = judged("warning: w\nerror[E1]: a\n --> x\nerror: b\n --> y").unwrap_err();
        assert_eq!(first, fault!("cargo", "system": "linux", "said": "error[E1]: a\n --> x"));
        let said = "warning: ring@1: error\nerror: failed to run custom build command for `ring v1.0.0`\nCaused by:\n";
        let wanted = json!({"system":"linux","not_checked":"builds_c","package":"ring v1.0.0"});
        assert_eq!(judged(said).unwrap(), wanted);
    }

    #[test]
    fn an_error_is_said_once() {
        let both = |of_test: &str| {
            let clippy = fault!("cargo", "argv": ["clippy"], "said": "error: a\n --> x\nerror: b\n --> y");
            Fault::all(vec![clippy, fault!("cargo", "argv": ["test"], "said": of_test)])
        };
        assert_eq!(super::once(both("error: a\n --> x\nerror: c\n --> z")), both("error: c\n --> z"));
    }

    #[test]
    fn ci_states_preserve_incomplete_and_failed_runs() {
        let run = |status: &str, conclusion: &str| Run {
            id: 42,
            workflow: "engine".into(),
            status: status.into(),
            conclusion: conclusion.into(),
            seconds: 0,
        };
        assert_eq!(state(&[]), "missing");
        assert_eq!(state(&[run("queued", "")]), "pending");
        assert_eq!(state(&[run("completed", "success"), run("in_progress", "")]), "pending");
        assert_eq!(state(&[run("completed", "success"), run("completed", "skipped")]), "passed");
        for conclusion in ["", "cancelled", "timed_out", "failure", "action_required"] {
            assert_eq!(state(&[run("in_progress", ""), run("completed", conclusion)]), "failed");
        }
    }

    #[test]
    fn ci_reports_cancelled_jobs_without_logs() {
        let run = Run {
            id: 42,
            workflow: "engine".into(),
            status: "completed".into(),
            conclusion: "failure".into(),
            seconds: 0,
        };
        let detail = failure("owner/repo", &run, &|args| match args {
            ["run", "view", "42", ..] => Ok(r#"[{"id":123,"name":"managed-mac","conclusion":"cancelled"}]"#.into()),
            ["api", "repos/owner/repo/check-runs/123/annotations", ..] => Ok(r#"["no runner available"]"#.into()),
            _ => panic!("{args:?}"),
        });
        assert_eq!(detail["jobs"][0]["annotations"][0], "no runner available");
        let missing = failure("owner/repo", &run, &|_| Err("not available".into()));
        assert_eq!(missing["url"], "https://github.com/owner/repo/actions/runs/42");
        assert_eq!(missing["conclusion"], "failure");
    }
}
