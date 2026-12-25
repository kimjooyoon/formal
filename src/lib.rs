mod attack;
mod blank;
mod builds;
mod check;
mod docs;
mod fast;
mod graph;
mod hook;
mod map;
mod measure;
mod mutants;
mod near;
mod order;
mod part;
mod pin;
mod record;
mod remote;
#[rustfmt::skip]
mod rules;
mod setup;
mod ship;
mod steady;
mod subject;
mod switch;
mod tasks;
mod worktree;

use std::error::Error;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

// The tool worked, and the answer is no: not a failed call.
#[derive(Debug)]
struct Verdict(String);

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for Verdict {}

const MISTAKES: usize = 160;

const TOOLS: [(&str, &[(&str, &str)]); 6] = [
    (
        "know",
        &[
            (
                "graph [--nav [ID]|--state [ID..]|--edit|--list|ID..|-]",
                "root IDs, all IDs or the dependency-first JSON slice; - reads [--linked] [REPO/]ID... lines, one answer or error each; restart after edits",
            ),
            ("status", "what isn't as usual here"),
            ("find WORDS", "matching code, tests, specs and plans in all sibling repositories"),
            (
                "impact [NAME]",
                "direct and indirect users in all sibling repositories; without NAME: what unpublished changes reach, which no test reaches, which test promises changed",
            ),
            ("show NAME..", "the definition alone"),
            (
                "query -",
                "read find WORDS, find-ids WORDS (REPO/FILE:LINE~MARK, usable as NAME; refused once changed, moved or deleted), ids NAME.., show NAME.., show-each NAME.. (as show, or each body once where that is shorter), impact NAME, tests NAME.. (test locations), bundle [rows=N] [bytes=N] [have=ID].. NAME.. (definitions, all users, tests and checks, or what is missing; no body for have), checks-each NAME.. (independent plans), checks-map NAME.. (plans and test membership) checks [NAME..] (commands for names or dirty files), handoff [NAME..] (checks and their basis: commit, patch and Cargo.lock of each repository), reuse [BASIS] (whether that plan still stands, else what changed and a new one; a plan is never a pass) and phases (microseconds, bytes and repositories indexed since the last one) from stdin on one repository snapshot. One JSON answer or error per line. Files are read again after an edit",
            ),
            ("unused", "code that no sibling repository uses"),
        ],
    ),
    (
        "prove",
        &[
            ("check [--fresh]", "prove specs, run Z3, compare generated files; --fresh ignores the last result"),
            ("attack", "break spec copies as spec/attacks.txt says; check must notice"),
            ("gen", "write the generated files"),
        ],
    ),
    (
        "try",
        &[
            ("verify", "run the current workspace checks and exact measurements, returning JSON"),
            (
                "verify --all [SIBLING...]",
                "run locked tests in all managed sibling workspaces plus named siblings, then exact measurements, returning JSON",
            ),
            ("test", "check the Rust code: format, clippy, tests"),
            ("test lint", "all of it but the tests"),
            ("test AT/OF", "one part of the tests, the first is 0/OF; each target is in exactly one"),
            ("local", "`test` for all changed repositories and their users, against each other's working trees"),
            ("local CARGO..", "Cargo against the siblings' working trees, as in `local test`"),
            (
                "weaken [since COMMIT [AT/OF]]",
                "make mistakes in code changed since the push, or COMMIT; show those no test notices",
            ),
            (
                "weaken FILE",
                "the same with the mistakes in FILE, or stdin for -: lines `attack FILE: NAME`, `- OLD`, `+ NEW`",
            ),
            (
                "weaken calibrate [COMMIT]",
                "let all tests see such mistakes, and keep which to run first while tests and compiler stay the same: target/weaken-order",
            ),
            (
                "trial blank [CASE [SUBJECT]]",
                "a copy of a fixed commit for one agent whose helpers are todo!(), what to ask of it and how to judge it; without CASE: all cases and the tests they withhold",
            ),
            (
                "trial plan [TASK ARM [SUBJECT]]",
                "the same with a question that is looked up by separate|checks-map; without TASK: what both arms came to, and which to choose",
            ),
            ("trial edit [TASK ARM [SUBJECT]]", "the same with a change that was really made, looked up by names|ids"),
            (
                "trial judge RUN..",
                "each on a new copy with hidden inputs and all tests, or against the present answer; what fails runs once more alone",
            ),
            (
                "trial void RUN..",
                "mark runs as not to be counted by `trial plan` and `trial edit`; RUN as for the judge, which still takes them",
            ),
            (
                "measure [NAME [COMMIT]]",
                "compare with the published version or COMMIT: ignored tests that print `measured NAME NUMBER UNIT` (less is better) or `answered QUESTION = ANSWER`; a line `under mode=alone|shared processes=N sessions=N at_once=N span=WHAT` before them says how, and shared is compared with alone in units like KiB/group, KiB/process, ms/request; raw runs: target/measures.jsonl",
            ),
        ],
    ),
    (
        "publish",
        &[
            (
                "ship MESSAGE [FOLDER..]",
                "test and push this and FOLDERs; test, move and push their users; prints `impact`",
            ),
            (
                "ship --ci MESSAGE [FOLDER..]",
                "the same without a test here: the CI has passed exactly these commits, with each other and with the same packages, else refused with the reason",
            ),
            (
                "ci --work [--weaken]",
                "push the commits of this worktree, and of those with its name in the sibling repositories, as work/NAME; when all runs for exactly them are over, one JSON value: repository, job, conclusion, why. Costs nothing here; wait in the background. --weaken: here also `weaken`, on several machines",
            ),
            (
                "ci",
                "wait for the CI of HEAD here and in all siblings, in the background; a passed HEAD answers at once",
            ),
            ("new NAME DESCRIPTION", "make a sibling repository; publishes nothing"),
            ("pack", "make the package for setup"),
        ],
    ),
    (
        "keep",
        &[
            ("setup [--build]", "get the provers; --build from source"),
            ("clean [FOLDER]", "delete large builds of all known repositories; FOLDER adds one"),
            ("worktree list", "the open worktrees"),
            ("worktree new NAME", "a branch in its own folder"),
            (
                "worktree remove NAME",
                "needs no uncommitted work; keeps an unmerged branch, deletes work/NAME on origin with its caches",
            ),
        ],
    ),
    ("run by itself", &[("hook", "Claude Code runs it")]),
];

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some(code) = subject::call(&args) {
        return code;
    }
    if let Err(error) = hook::renew() {
        eprintln!("the hooks stay as they are: {error}");
    }
    match dispatch(&args) {
        Ok(done) => {
            if !done.is_empty() {
                println!("{done}");
            }
            ExitCode::SUCCESS
        }
        Err(error) if error.is::<Verdict>() && args.starts_with(&["ci", "--work"]) => {
            println!("{error}");
            ExitCode::FAILURE
        }
        Err(error) if args.first() == Some(&"verify") || args.starts_with(&["ci", "--work"]) => {
            println!("{}", serde_json::json!({"error":error.to_string()}));
            ExitCode::FAILURE
        }
        Err(error) if args == ["hook"] => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
        Err(error) => {
            println!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[&str]) -> Result<String> {
    let args: &[&str] = if args.is_empty() { &["graph", "--nav"] } else { args };
    if args == ["hook"] {
        return hook::hook();
    }
    let here = std::env::current_dir()?;
    if !names().any(|(_, name)| name == args[0]) {
        fast::run(args[0], &args[1..])?;
    }
    enter(&here)?;
    let work = || run_tool(args, &here);
    if std::env::var_os("FORMAL_ROOT").is_some() { work() } else { record::timed(args[0], Path::new("."), work) }
}

fn help(name: &str) -> Result<String> {
    let about = |(call, does): &(&str, &str)| (first(call) == name).then(|| format!("{call}: {does}"));
    let lines: Vec<String> = TOOLS.iter().flat_map(|(_, tools)| tools.iter().filter_map(about)).collect();
    if lines.is_empty() { Err(format!("no tool {name}").into()) } else { Ok(lines.join("\n")) }
}

fn first(call: &str) -> &str {
    call.split(' ').next().unwrap_or(call)
}

fn names() -> impl Iterator<Item = (&'static str, &'static str)> {
    let mut names: Vec<_> =
        TOOLS.iter().flat_map(|(purpose, tools)| tools.iter().map(move |(call, _)| (*purpose, first(call)))).collect();
    names.dedup();
    names.into_iter()
}

fn enter(folder: &Path) -> Result<()> {
    if let Ok(root) = std::env::var("FORMAL_ROOT") {
        return Ok(std::env::set_current_dir(root)?);
    }
    let is_root = |folder: &&Path| folder.join(".git").exists();
    let root = folder.ancestors().find(is_root).ok_or_else(|| format!("{}: no repository", folder.display()))?;
    std::env::set_current_dir(root)?;
    builds::manage(Path::new("."))
}

fn run_tool(args: &[&str], here: &Path) -> Result<String> {
    let published = format!("origin/{}", rules::BASE_BRANCH);
    match args {
        ["graph", ids @ ..] => graph::query(ids),
        ["status"] => status(),
        ["verify"] => map::Map::workspace()?.verify(),
        ["verify", "--all", extra @ ..] => map::Map::workspace()?.verify_all(extra),
        ["query", "-"] => map::Map::workspace()?.query(std::io::stdin().lock(), std::io::stdout().lock()),
        ["find", words @ ..] if !words.is_empty() => map::Map::load()?.find(words),
        ["impact"] => map::Map::load()?.impact(None),
        ["impact", name] => map::Map::load()?.impact(Some(name)),
        ["show", names @ ..] if !names.is_empty() => map::Map::load()?.show(names),
        ["unused"] => map::unused(),
        ["trial", "blank"] => blank::list(),
        ["trial", "blank", case] => blank::start(case, None),
        ["trial", "blank", case, subject] => blank::start(case, Some(subject)),
        ["trial", "plan"] => tasks::plan_arms(),
        ["trial", "plan", task, arm] => tasks::plan(task, arm, None),
        ["trial", "plan", task, arm, subject] => tasks::plan(task, arm, Some(subject)),
        ["trial", "edit"] => tasks::edit_arms(),
        ["trial", "edit", task, arm] => tasks::edit(task, arm, None),
        ["trial", "edit", task, arm, subject] => tasks::edit(task, arm, Some(subject)),
        ["trial", "judge", runs @ ..] if !runs.is_empty() => subject::judge(runs),
        ["trial", "void", runs @ ..] if !runs.is_empty() => subject::void(runs),
        ["measure"] => measure::measure("", &published),
        ["measure", name] => measure::measure(name, &published),
        ["measure", name, commit] => measure::measure(name, commit),
        ["check"] => check::check(false),
        ["check", "--fresh"] => check::check(true),
        ["attack"] => attack::attack(),
        ["gen"] => docs::generate(),
        ["test"] => ship::test(Path::new("."), &[]),
        ["test", "lint"] => ship::lint_alone(Path::new(".")),
        ["test", part] => part::test(Path::new("."), part::Part::read(part)?),
        ["ship", "--push", message] => ship::push(message),
        ["ship", message, with @ ..] => {
            let (is_by_ci, message, with) = match (*message, with) {
                ("--ci", [message, with @ ..]) => (true, message, with),
                _ => (false, message, with),
            };
            let mut folders = Vec::new();
            for name in with {
                folders.push(here.join(name).canonicalize().map_err(|e| format!("{name}: {e}"))?);
            }
            // The map takes a compiler's work, which a ship by the CI spares this machine.
            let reached = if is_by_ci { Ok(String::new()) } else { map::Map::load().and_then(|map| map.impact(None)) };
            let reached = reached.unwrap_or_default();
            Ok(format!("{}\n{reached}", ship::ship(message, &folders, is_by_ci)?).trim_end().into())
        }
        ["ci"] => ship::ci(),
        ["ci", "--once"] => ship::ci_once(),
        ["ci", "--work"] => remote::hand(false),
        ["ci", "--work", "--weaken"] => remote::hand(true),
        ["local"] => ship::local(),
        ["local", cargo @ ..] if !cargo.is_empty() => near::local(cargo),
        ["weaken"] => attack::weaken(&mutants::since(Path::new("."), &published, MISTAKES)?),
        ["weaken", "since", commit] => attack::weaken(&mutants::since(Path::new("."), commit, MISTAKES)?),
        ["weaken", "since", commit, part] => {
            let (part, all) = (part::Part::read(part)?, mutants::since(Path::new("."), commit, MISTAKES)?);
            let mine = all.into_iter().enumerate().filter(|(at, _)| part.has(*at));
            attack::weaken(&mine.map(|(_, mistake)| mistake).collect::<Vec<_>>())
        }
        ["weaken", "calibrate"] => attack::calibrate(&mutants::since(Path::new("."), &published, MISTAKES)?),
        ["weaken", "calibrate", commit] => attack::calibrate(&mutants::since(Path::new("."), commit, MISTAKES)?),
        ["weaken", "-"] => attack::weaken_as("-", &std::io::read_to_string(std::io::stdin())?),
        ["weaken", file] => {
            let text = std::fs::read_to_string(here.join(file)).map_err(|e| format!("{file}: {e}"))?;
            attack::weaken_as(file, &text)
        }
        ["new", name, description] => ship::new(name, description),
        ["setup"] => setup::setup(),
        ["setup", "--build"] => setup::build(),
        ["pack"] => setup::pack(),
        ["clean"] => setup::clean(),
        ["clean", folder] => builds::manage(&here.join(folder)).and_then(|()| setup::clean()),
        ["worktree", "new", name] => worktree::new(name),
        ["worktree", "list"] => worktree::list(),
        ["worktree", "remove", name] => worktree::remove(name),
        _ => Err(format!("no tool {}\nnext: cargo formal graph --nav @tools", args.join(" ")).into()),
    }
}

fn status() -> Result<String> {
    let git = |args: &[&str]| git(Path::new("."), args);
    let mut lines = Vec::new();
    if setup::installed().is_err() {
        lines.push("the provers are missing: cargo formal setup".to_string());
    }
    let branch = git(&["branch", "--show-current"])?;
    if branch != rules::BASE_BRANCH {
        lines.push(format!("on branch {branch}"));
    }
    let changed = git(&["status", "--short"])?;
    if !changed.is_empty() {
        lines.push(format!("uncommitted:\n{changed}"));
    }
    if setup::free_mib()? < rules::MIN_FREE_MIB {
        lines.push("the disk fills up: cargo formal clean".to_string());
    }
    lines.extend(record::slower()?);
    Ok(lines.join("\n"))
}

fn command_error(command: &Command, error: impl std::fmt::Display) -> String {
    let mut message = format!("{:?}: {error}", command.get_program());
    for (key, value) in command.get_envs() {
        if key == "GH_TOKEN"
            && let Some(token) = value.and_then(|s| s.to_str()).filter(|s| !s.is_empty())
        {
            message = message.replace(token, "[redacted]");
        }
    }
    message
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status().map_err(|e| command_error(command, e))?;
    if status.success() { Ok(()) } else { Err(command_error(command, status).into()) }
}

fn output(command: &mut Command) -> Result<String> {
    let output = command.output().map_err(|e| command_error(command, e))?;
    if !output.status.success() {
        return Err(command_error(command, String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_string())
}

fn write(path: &Path, text: impl AsRef<[u8]>) -> Result<()> {
    std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    Ok(std::fs::write(path, text)?)
}

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    output(Command::new("git").arg("-C").arg(folder).args(args))
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(folder: &Path, name: impl std::fmt::Display, command: &mut Command) -> Result<Scratch> {
        let path = std::path::absolute(folder)?.join(format!("target/scratch-{name}"));
        _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)?;
        command.env("TMPDIR", &path).env("LINES_CACHE", path.join("cache"));
        Ok(Scratch(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(folder).arg(args[0]);
    config.iter().for_each(|config| _ = command.args(["--config", config]));
    command.args(&args[1..]);
    command
}

fn tracked(folder: &Path) -> Result<Vec<String>> {
    let listing = git(folder, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
    let files: std::collections::BTreeSet<&str> = listing.split_terminator('\0').collect();
    Ok(files.into_iter().filter(|file| folder.join(file).is_file()).map(str::to_string).collect())
}

fn digest(what: impl Hash) -> String {
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

// Whether this state is the one that passed last. In CI target/ may come from elsewhere, so there nothing has passed yet.
fn is_kept(at: &Path, state: impl FnOnce() -> Result<String>) -> bool {
    std::env::var_os("CI").is_none()
        && std::fs::read_to_string(at).is_ok_and(|kept| state().is_ok_and(|now| now == kept))
}

fn files(folder: &Path, extension: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            let is_other = path.join(".git").exists();
            if !is_other && ![".tools", ".git", "target"].iter().any(|skipped| name == *skipped) {
                found.extend(files(&path, extension)?);
            }
        } else if path.extension().is_some_and(|e| e == extension) {
            found.push(path.strip_prefix(".").unwrap_or(&path).display().to_string());
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("formal-{name}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn failed_commands_keep_credentials_out_of_diagnostics() {
        let private = "private-test-value";
        let mut missing = Command::new("formal-missing-test-command");
        missing.env("GH_TOKEN", private).env("OTHER", private).arg(private);
        for error in [run(&mut missing).unwrap_err(), output(&mut missing).unwrap_err()] {
            assert!(!error.to_string().contains(private));
            assert!(error.to_string().contains("formal-missing-test-command"));
        }
        let mut echo = Command::new("sh");
        echo.env("GH_TOKEN", private).args(["-c", r#"echo "failed $GH_TOKEN" >&2; exit 1"#]);
        let error = output(&mut echo).unwrap_err().to_string();
        assert!(error.contains("failed [redacted]") && !error.contains(private));
    }
}
