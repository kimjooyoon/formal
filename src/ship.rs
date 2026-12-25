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

pub fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Result<String> {
    record::timed(args[0], folder, || run_cargo(folder, config, args, SHOWN))
}

fn run_cargo(folder: &Path, config: &[String], args: &[&str], most: usize) -> Result<String> {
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
        return Ok(format!("{} {seconds} s {}", args[0], compiled.join(" ")).trim_end().into());
    }
    let news = news[..news.len().min(most)].join("\n");
    Err(format!("cargo {} in {}\n{news}", args[0], folder.display()).into())
}

pub fn test(folder: &Path, config: &[String]) -> Result<String> {
    if !folder.join("src").exists() {
        return Ok("ok".into());
    }
    let is_alone = !near::is_patched(config);
    let tested = folder.join("target/tested");
    if is_alone {
        if is_kept(&tested, || Ok(digest(code(folder)?))) {
            return Ok("ok".into());
        }
        cargo(folder, &[], &["fmt", "--check"])?;
    }
    let work = || {
        let works: [Box<dyn FnOnce() -> Result<String> + Send>; 2] =
            [Box::new(|| lint(folder, config)), Box::new(|| cargo(folder, config, &TEST))];
        side_by_side(works.into()).map_err(|errors| once(&errors.to_string()).into())
    };
    let (state, done) = steady(TRIES, || code(folder), work)?;
    if is_alone {
        fs::write(tested, digest(state))?;
    }
    Ok(format!("ok: {}", done.join(", ")))
}

// What only the other system compiles is checked here too, where clippy already built the rest.
fn lint(folder: &Path, config: &[String]) -> Result<String> {
    let clippy = cargo(folder, config, &CLIPPY)?;
    let elsewhere = elsewhere(folder, config)?;
    Ok([clippy, elsewhere].into_iter().filter(|said| !said.is_empty()).collect::<Vec<_>>().join(", "))
}

// All of `test` but the tests.
pub fn lint_alone(folder: &Path) -> Result<String> {
    cargo(folder, &[], &["fmt", "--check"])?;
    Ok(format!("ok: {}", lint(folder, &[])?))
}

fn elsewhere(folder: &Path, config: &[String]) -> Result<String> {
    let (system, target) = ELSEWHERE;
    let mut libraries = Command::new("rustc");
    libraries.current_dir(folder).args(["--print", "target-libdir", "--target", target]);
    if !output(&mut libraries).is_ok_and(|path| Path::new(&path).is_dir()) {
        return Ok(String::new());
    }
    let args = ["check", "--target", target, "--target-dir", "target/clippy", "--release", "--tests"];
    // The reason stands after all that the build scripts of others say.
    match record::timed(system, folder, || run_cargo(folder, config, &args, usize::MAX)) {
        Ok(said) => Ok(format!("{system} {said}")),
        Err(error) => judged(system, &error.to_string()),
    }
}

// The first error alone. C code needs a compiler for the other system, which says nothing about the Rust code.
fn judged(system: &str, said: &str) -> Result<String> {
    if let Some(script) = said.lines().find(|line| line.contains("failed to run custom build command for")) {
        let package = script.split('`').nth(1).unwrap_or(script);
        return Ok(format!("{system} not checked: {package} builds C code"));
    }
    let is_error = |line: &&str| line.starts_with("error");
    let mut lines = said.lines().skip_while(|line| !is_error(line));
    let first = lines.next().unwrap_or(said);
    let rest = lines.take_while(|line| !is_error(line) && !line.starts_with("warning"));
    Err(format!("{system}: {}", iter::once(first).chain(rest).collect::<Vec<_>>().join("\n")).into())
}

fn once(errors: &str) -> String {
    let is_error = |line: &str| line.starts_with("error");
    let (mut seen, mut is_new) = (BTreeSet::new(), true);
    let new = errors.lines().filter(|line| {
        is_new = if is_error(line) { seen.insert(*line) } else { is_new || line.starts_with("cargo ") };
        is_new
    });
    new.collect::<Vec<_>>().join("\n")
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
        let compiler =
            scope.spawn(|| output(Command::new("rustc").current_dir(folder).arg("-vV")).map_err(|e| e.to_string()));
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

pub fn ship(message: &str, with: &[PathBuf], is_by_ci: bool) -> Result<String> {
    if message.trim().is_empty() {
        return Err("say what changed: cargo formal ship MESSAGE".into());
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
            let next = "if it belongs to this, add the folder after the message";
            return Err(format!("{}: it has uncommitted work\nnext: {next}", folder.display()).into());
        }
        changed.insert(folder.clone(), paths);
    }
    let (written, mut shipped) = (Mutex::default(), BTreeMap::new());
    let done = ship_all(message, &given, is_by_ci, &waves, &written, &mut shipped);
    let done = done.map_err(|error| {
        put_back(&changed, &written.lock().expect("no panic"), &shipped);
        let done: Vec<&String> = shipped.keys().collect();
        if done.is_empty() { error } else { format!("{error}\nbut these are pushed: {done:?}").into() }
    });
    done.map(|()| {
        let names: Vec<&str> = shipped.keys().map(String::as_str).collect();
        format!("pushed {}\nnext: cargo formal ci, which waits for the CI", names.join(" "))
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
            return Err("the code has changed since the CI judged it".into());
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
            if let Some((address, _)) = sources(&fs::read_to_string(folder.join("Cargo.lock"))?).get(TOOL) {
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
        Err(format!("{}: {said}{errors}", folder.display()).trim().into())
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
        note(said.lines().filter_map(|line| line.strip_prefix("wrote ")).map(str::to_string).collect());
        tool.call(folder, &["check"])
    });
    said.map_err(|error| format!("{error}\nthe {TOOL} that Cargo.lock names from now on refuses this"))?;
    Ok(())
}

// Only one at a time changes a folder; the others wait.
fn held(given: &[PathBuf]) -> Result<(Vec<Vec<PathBuf>>, Vec<File>)> {
    loop {
        let waves = family(given)?;
        let mut all = waves.concat();
        all.sort();
        let start = Instant::now();
        let hold =
            |folder: &PathBuf| wait_for(&folder.join("target/ship.lock"), &format!("a ship in {}", folder.display()));
        let held = all.iter().map(hold).collect::<Result<Vec<_>>>()?;
        // What was shipped meanwhile may have other users.
        if start.elapsed() < LOOK || family(given)? == waves {
            return Ok((waves, held));
        }
    }
}

const LOOK: Duration = Duration::from_millis(100);

pub fn wait_for(path: &Path, what: &str) -> Result<File> {
    fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    let file = File::options().append(true).create(true).open(path)?;
    let start = Instant::now();
    while let Err(error) = file.try_lock() {
        if let fs::TryLockError::Error(error) = error {
            return Err(format!("{}: {error}", path.display()).into());
        }
        if start.elapsed().as_secs() >= rules::WAIT_SECONDS {
            return Err(format!("{what} takes longer than {} s", rules::WAIT_SECONDS).into());
        }
        sleep(LOOK.min(start.elapsed() / 4 + Duration::from_millis(1)));
    }
    Ok(file)
}

// Two at once can't move the same branch of origin.
pub fn with_origin(folder: &Path, args: &[&str]) -> Result<String> {
    let common = git(folder, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let _held = wait_for(&Path::new(&common).join("formal.lock"), &format!("Git in {}", folder.display()))?;
    git(folder, args)
}

pub fn local() -> Result<String> {
    let mut changed = Vec::new();
    for folder in around()? {
        // Without the branch of origin nothing is known to be published.
        let ahead = git(&folder, &["rev-list", "-1", &format!("origin/{}..HEAD", rules::BASE_BRANCH)]);
        if !git(&folder, &["status", "--short"])?.is_empty() || ahead.map_or(true, |commit| !commit.is_empty()) {
            changed.push(folder);
        }
    }
    if changed.is_empty() {
        return Ok("ok: nothing unpublished".into());
    }
    let all = family(&changed)?.concat();
    let test = |folder: &PathBuf| Ok(format!("{} {}", package(folder)?, near::test(folder, &all)?));
    Ok(side_by_side(all.iter().map(|folder| || test(folder)).collect())?.join("\n"))
}

pub fn around() -> Result<Vec<PathBuf>> {
    let here = Path::new(".").canonicalize()?;
    let around = here.parent().ok_or("no folder around this one")?;
    let mut all: Vec<PathBuf> = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir()).collect();
    all.retain(|folder| folder.parent() == Some(around) && *folder != here);
    all.push(here);
    Ok(all)
}

pub fn ci() -> Result<String> {
    Ok(side_by_side(around()?.iter().map(|folder| || watched(folder)).collect())?.join("\n"))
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

fn family(given: &[PathBuf]) -> Result<Vec<Vec<PathBuf>>> {
    let known = builds::known()?.into_iter().filter(|folder| folder.join(".git").is_dir());
    let all: BTreeSet<PathBuf> = given.iter().cloned().chain(known).collect();
    let given_addresses: Vec<String> = given.iter().filter_map(|folder| address(folder).ok()).collect();
    let (mut addresses, mut locks) = (BTreeMap::new(), Vec::new());
    for folder in all {
        let remote = address(&folder).ok();
        // The main checkout of a worktree that is given has nothing of its own to ship.
        if !given.contains(&folder) && remote.as_ref().is_some_and(|remote| given_addresses.contains(remote)) {
            continue;
        }
        if !given.contains(&folder) && remote.as_deref().and_then(github_name).is_none() {
            continue;
        }
        let lock = git(&folder, &["show", "HEAD:Cargo.lock"]).unwrap_or_default();
        if let Some(address) = remote {
            addresses.insert(address, folder.clone());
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
            return Err(format!("these repositories use each other: {:?}", left.keys()).into());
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

fn watched(folder: &Path) -> Result<String> {
    let seconds = watch(folder)?;
    Ok(format!("ok: {} {}, CI {seconds} s", package(folder)?, git(folder, &["rev-parse", "--short", "HEAD"])?))
}

pub fn push(message: &str) -> Result<String> {
    let here = Path::new(".");
    with_origin(here, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    let base = format!("origin/{}", rules::BASE_BRANCH);
    if git(here, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_err() {
        return Err(format!("{base} has commits that aren't here\nnext: git rebase {base}").into());
    }
    docs::generate()?;
    pin::pin(here)?;
    cargo(here, &[], &["fmt"])?;
    let checked = tree()?;
    let works: [fn() -> Result<String>; 3] = [
        || record::timed("check", Path::new("."), || check::check(false)),
        || record::timed("attack", Path::new("."), attack::attack),
        || test(Path::new("."), &[]),
    ];
    side_by_side(works.into())?;
    let is_checked = |now: &str| -> Result<()> {
        let paths = git(here, &["diff-tree", "-r", "--name-only", &checked, now])?;
        let paths: Vec<String> = paths.lines().map(str::to_string).collect();
        if paths.is_empty() { Ok(()) } else { Err(conflict(&paths).into()) }
    };
    is_checked(&tree()?)?;
    git(here, &["add", "-A"])?;
    is_checked(&git(here, &["write-tree"])?)?;
    if git(here, &["diff", "--cached", "--quiet"]).is_err() {
        git(here, &["commit", "-q", "-m", message])?;
    }
    with_origin(here, &["push", "-q", "origin", &format!("HEAD:{}", rules::BASE_BRANCH)])?;
    Ok("ok".into())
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
        let running: Vec<_> = works.into_iter().map(|work| scope.spawn(|| work().map_err(|e| e.to_string()))).collect();
        running.into_iter().map(|work| work.join().expect("no panic")).collect()
    });
    let errors: Vec<&str> = results.iter().filter_map(|result| result.as_ref().err().map(String::as_str)).collect();
    if errors.is_empty() { Ok(results.into_iter().flatten().collect()) } else { Err(errors.join("\n").into()) }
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
        let repo = github_name(&url).ok_or("CI requires a GitHub origin")?;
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

pub fn ci_once() -> Result<String> {
    let report = |folder: &PathBuf| -> Result<serde_json::Value> {
        Ok(Ci::new(folder).and_then(|ci| ci.snapshot()).unwrap_or_else(|e| {
            serde_json::json!({
                "repo":folder.file_name().and_then(|s|s.to_str()),"state":"unknown","error":e.to_string()
            })
        }))
    };
    let repos = side_by_side(around()?.iter().map(|folder| || report(folder)).collect())?;
    Ok(serde_json::json!({"repos":repos,"_links":{"wait":{"argv":["cargo","formal","ci"]}}}).to_string())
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
        return Err(format!("{}: {} isn't pushed", package(folder)?, &head[..7]).into());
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
                return Err(format!("{}: no CI started for {}", ci.repo, ci.head).into());
            }
            let Some(failed) = runs.iter().find(|r| r.failed()) else {
                return Ok(runs.iter().map(|r| r.seconds).max().unwrap_or_default());
            };
            let log = ci.gh(&["run", "view", &failed.id.to_string(), "--log-failed"]).unwrap_or_default();
            let lines: Vec<&str> = log.lines().map(|line| line.rsplit('\t').next().unwrap_or(line)).collect();
            return Err(format!(
                "{}: {}\n{}",
                ci.repo,
                ci.failure(failed),
                lines[lines.len().saturating_sub(40)..].join("\n")
            )
            .into());
        }
        sleep(Duration::from_secs(3));
    }
    Err(format!("{}: the CI is still running after 15 minutes", ci.repo).into())
}

fn address(folder: &Path) -> Result<String> {
    Ok(git(folder, &["config", "--get", "remote.origin.url"])?.trim_end_matches(".git").to_string())
}

pub fn package(folder: &Path) -> Result<String> {
    Ok(address(folder)?.rsplit('/').next().unwrap_or_default().to_string())
}

fn update(folder: &Path, moved: &BTreeMap<String, String>, shipped: &Shipped) -> Result<()> {
    let lock = || -> Result<BTreeMap<String, String>> {
        let all = sources(&fs::read_to_string(folder.join("Cargo.lock"))?);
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
    Err(format!("{}: Cargo.lock doesn't keep its commits", folder.display()).into())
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

pub fn new(name: &str, description: &str) -> Result<String> {
    worktree::check_name(name)?;
    let folder = Path::new("..").canonicalize()?.join(name);
    if folder.exists() {
        return Err(format!("{} is there already", folder.display()).into());
    }
    let url = address(Path::new("."))?;
    let (owner, _) = url.rsplit_once('/').ok_or("the address of origin has no owner")?;
    let toml = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\
         description = {description:?}\n\n[workspace]\nmembers = [\"tools\"]\n\n[dependencies]\n\n\
         [profile.release]\noverflow-checks = true\n"
    );
    let project = fs::read_to_string("spec/antt/antt-project.json")?.replace(&package(Path::new("."))?, name);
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
    Ok(format!("{}\nnext: make {owner}/{name} on GitHub, then cargo formal ship MESSAGE", folder.display()))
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

    use super::{Run, code, failure, own_code, state};
    use crate::git;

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
            super::side_by_side(works.map(|work| move || Ok(work?)).into()).map_err(|error| error.to_string())
        };
        assert_eq!(works([Ok(1), Ok(2), Ok(3)]), Ok(vec![1, 2, 3]));
        assert_eq!(works([Err("a"), Ok(2), Err("b")]), Err("a\nb".into()));
    }

    #[test]
    fn only_the_first_error_for_the_other_system_is_said() {
        let said = "cargo check in .\nwarning: w\nerror[E1]: a\n --> x\nerror: b\n --> y";
        assert_eq!(super::judged("linux", said).unwrap_err().to_string(), "linux: error[E1]: a\n --> x");
        let said = "cargo check in .\nwarning: ring@1: error\nerror: failed to run custom build command for `ring v1.0.0`\nCaused by:\n";
        assert_eq!(super::judged("linux", said).unwrap(), "linux not checked: ring v1.0.0 builds C code");
    }

    #[test]
    fn an_error_is_said_once() {
        let errors = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: a\n --> x\nerror: c\n --> z";
        let said = "cargo clippy in .\nerror: a\n --> x\nerror: b\n --> y\ncargo test in .\nerror: c\n --> z";
        assert_eq!(super::once(errors), said);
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
