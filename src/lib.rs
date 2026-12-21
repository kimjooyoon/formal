//! Checks formal specifications, and generates documents and code from them.
//!
//! A repository that uses this has a program of one line, `fn main() -> ExitCode { formal::main() }`,
//! and the alias `cargo formal` for it. `cargo formal help` lists the tools. They say only what the caller needs.

mod attack;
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
mod record;
#[rustfmt::skip]
mod rules;
mod setup;
mod ship;
mod switch;
mod time;
mod trial;
mod worktree;

use std::error::Error;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// How many mistakes `weaken` tries by itself.
const MISTAKES: usize = 160;

/// What the tools are for, and for each what to write and what it does.
const TOOLS: [(&str, &[(&str, &str)]); 6] = [
    (
        "know",
        &[
            (
                "graph [--list|ID..]",
                "return root IDs, all IDs or the dependency-first JSON slice for the requested tasks",
            ),
            ("status", "what isn't as usual here; a session starts with it"),
            (
                "find WORDS",
                "what the code, the tests, the specs and the plans of all repositories next to this one say about that",
            ),
            (
                "impact [NAME]",
                "what uses this, also through others, in all these repositories; without a name, what the unpublished changes reach, which of them no test reaches, and which promises of tests are others now",
            ),
            ("show NAME..", "the code, the test or the definition with this name, instead of its whole file"),
            (
                "query -",
                "read find WORDS, show NAME.., impact NAME, tests NAME.. (test locations), checks-each NAME.. (independent plans), checks-map NAME.. (plans and test membership) or checks [NAME..] (commands for names or dirty files) from stdin on one repository snapshot. One JSON answer or error per line. Restart after edits",
            ),
            ("unused", "what no code in any of these repositories uses"),
            ("time [SESSION]", "where the time of an agent's session went"),
            (
                "tools",
                "these tools by purpose: how often each is used, fails and how long it takes, and which of them to improve",
            ),
            ("help [NAME]", "the tools, or how to call one"),
        ],
    ),
    (
        "prove",
        &[
            (
                "check [--fresh]",
                "prove the specs, run Z3, compare the generated files; --fresh ignores the last result",
            ),
            ("attack", "break copies of the specs as spec/attacks.txt says, and see that check notices"),
            ("gen", "write the files that the formal sources define"),
        ],
    ),
    (
        "try",
        &[
            ("test", "check the Rust code: format, clippy, tests"),
            (
                "local",
                "the same for all repositories with changes, and for those that use them, with each other as they are now",
            ),
            (
                "local CARGO..",
                "run Cargo, as in `local test`, with the repositories next to this one as they are now, also unpublished",
            ),
            (
                "weaken [since COMMIT]",
                "make small mistakes in the code that changed since it was pushed, or since COMMIT, and show those that no test notices",
            ),
            (
                "weaken FILE",
                "break copies of the code as FILE says, written like spec/attacks.txt, and see that the tests notice; - reads the input",
            ),
            ("trial", "how agents that had never seen the program got on with it, and what they guessed wrong"),
            ("trial new", "get the next one ready as spec/trial says; prints what to tell a new agent"),
            (
                "measure [NAME [COMMIT]]",
                "run the measurements here, or those with this name, next to the published version or COMMIT; they are ignored tests that print `measured NAME NUMBER UNIT`, less being better, or `answered QUESTION = ANSWER`, to see which answers are others now",
            ),
        ],
    ),
    (
        "publish",
        &[
            (
                "ship MESSAGE [FOLDER..]",
                "publish all that is here, and in those repositories; test and move all that use new code of them; says what `impact` does",
            ),
            ("ci", "wait for the CI of what was pushed, here and next to this; run it in the background and go on"),
            (
                "new NAME DESCRIPTION",
                "make another repository next to this one, with the same setup; publishes nothing",
            ),
            ("pack", "make the package that setup downloads"),
        ],
    ),
    (
        "keep",
        &[
            ("setup [--build]", "get the provers, once for all repositories; --build makes them from source"),
            (
                "clean [FOLDER]",
                "delete large builds of all repositories that use this tool; FOLDER adds another Cargo project",
            ),
            ("worktree list", "the open worktrees"),
            ("worktree new NAME", "a branch in its own folder, with the shared provers"),
            ("worktree remove NAME", "remove a worktree without uncommitted work; keeps an unmerged branch"),
        ],
    ),
    ("run by itself", &[("hook", "for Claude Code, which runs it by itself")]),
];

/// Prints a line of what the caller needs to go on, and nothing if that is nothing. What is wrong comes with the
/// command that helps, if there is one. A hook hands errors to the agent by the exit code 2 and the error output.
pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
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
    if let [] | ["help", ..] = args {
        return help(args.get(1).copied());
    }
    if args == ["hook"] {
        return hook::hook();
    }
    let here = std::env::current_dir()?;
    if !names().any(|(_, name)| name == args[0]) {
        fast::run(args[0], &args[1..])?;
    }
    enter(&here)?;
    let work = || run_tool(args, &here);
    // (copies that were broken on purpose say nothing about the tool)
    if matches!(args[0], "time" | "tools") || std::env::var_os("FORMAL_ROOT").is_some() {
        work()
    } else {
        record::timed(args[0], Path::new("."), work)
    }
}

/// The tools by purpose, or how to call this one.
fn help(name: Option<&str>) -> Result<String> {
    let Some(name) = name else {
        let names = |of: &str| names().filter(|(purpose, _)| *purpose == of).map(|(_, name)| name).collect::<Vec<_>>();
        let lines = TOOLS.map(|(purpose, _)| format!("to {purpose}: {}", names(purpose).join(" ")));
        return Ok(format!("{}\nhelp NAME: how to call one of them, and what it does", lines.join("\n")));
    };
    let about = |(call, does): &(&str, &str)| (first(call) == name).then(|| format!("{call}: {does}"));
    let lines: Vec<String> = TOOLS.iter().flat_map(|(_, tools)| tools.iter().filter_map(about)).collect();
    if lines.is_empty() { Err(format!("no tool {name}").into()) } else { Ok(lines.join("\n")) }
}

/// The name in a call.
fn first(call: &str) -> &str {
    call.split(' ').next().unwrap_or(call)
}

/// The purpose and the name of each tool.
fn names() -> impl Iterator<Item = (&'static str, &'static str)> {
    let mut names: Vec<_> =
        TOOLS.iter().flat_map(|(purpose, tools)| tools.iter().map(move |(call, _)| (*purpose, first(call)))).collect();
    names.dedup();
    names.into_iter()
}

/// Goes to the root of the worktree that holds this folder. All paths are relative to it.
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
        ["time"] => time::time(None),
        ["time", file] => time::time(Some(&here.join(file))),
        ["query", "-"] => map::Map::workspace()?.query(std::io::stdin().lock(), std::io::stdout().lock()),
        ["find", words @ ..] if !words.is_empty() => map::Map::load()?.find(words),
        ["impact"] => map::Map::load()?.impact(None),
        ["impact", name] => map::Map::load()?.impact(Some(name)),
        ["show", names @ ..] if !names.is_empty() => map::Map::load()?.show(names),
        ["unused"] => map::unused(),
        ["tools"] => record::tools(names()),
        ["trial"] => trial::show(),
        ["trial", "new"] => trial::new(),
        ["measure"] => measure::measure("", &published),
        ["measure", name] => measure::measure(name, &published),
        ["measure", name, commit] => measure::measure(name, commit),
        ["check"] => check::check(false),
        ["check", "--fresh"] => check::check(true),
        ["attack"] => attack::attack(),
        ["gen"] => docs::generate(),
        ["test"] => ship::test(Path::new("."), &[]),
        ["ship", "--push", message] => ship::push(message),
        ["ship", message, with @ ..] => {
            let mut folders = Vec::new();
            for name in with {
                folders.push(here.join(name).canonicalize().map_err(|e| format!("{name}: {e}"))?);
            }
            // (afterwards nothing is unpublished)
            let reached = map::Map::load().and_then(|map| map.impact(None)).unwrap_or_default();
            Ok(format!("{}\n{reached}", ship::ship(message, &folders)?).trim_end().into())
        }
        ["ci"] => ship::ci(),
        ["local"] => ship::local(),
        ["local", cargo @ ..] if !cargo.is_empty() => near::local(cargo),
        ["weaken"] => attack::weaken(&mutants::since(Path::new("."), &published, MISTAKES)?),
        ["weaken", "since", commit] => attack::weaken(&mutants::since(Path::new("."), commit, MISTAKES)?),
        ["weaken", "-"] => attack::weaken(&attack::parse(&std::io::read_to_string(std::io::stdin())?)?),
        ["weaken", file] => attack::weaken(&attack::parse(&std::fs::read_to_string(here.join(file))?)?),
        ["new", name, description] => ship::new(name, description),
        ["setup"] => setup::setup(),
        ["setup", "--build"] => setup::build(),
        ["pack"] => setup::pack(),
        ["clean"] => setup::clean(),
        ["clean", folder] => builds::manage(&here.join(folder)).and_then(|()| setup::clean()),
        ["worktree", "new", name] => worktree::new(name),
        ["worktree", "list"] => worktree::list(),
        ["worktree", "remove", name] => worktree::remove(name),
        _ => Err(format!("no tool {}\nnext: cargo formal help", args.join(" ")).into()),
    }
}

/// What isn't as usual. Nothing, if all is.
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

// Command's Debug output includes explicit environment variables, including credentials.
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

/// Runs a command that has to succeed, and shows what it prints.
fn run(command: &mut Command) -> Result<()> {
    let status = command.status().map_err(|e| command_error(command, e))?;
    if status.success() { Ok(()) } else { Err(command_error(command, status).into()) }
}

/// What a command that has to succeed prints, without the last line break.
fn output(command: &mut Command) -> Result<String> {
    let output = command.output().map_err(|e| command_error(command, e))?;
    if !output.status.success() {
        return Err(command_error(command, String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_string())
}

/// Writes a file, and makes the folder that it is in if there is none.
fn write(path: &Path, text: impl AsRef<[u8]>) -> Result<()> {
    std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    Ok(std::fs::write(path, text)?)
}

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    output(Command::new("git").arg("-C").arg(folder).args(args))
}

/// A folder for what a command and its tests leave behind. It is gone with this: else the next ones could find it, and it
/// would fill the disk.
struct Scratch(std::path::PathBuf);

impl Scratch {
    /// Nobody else may use this name in this folder at the same time.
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

/// Cargo in this folder, with these settings.
fn cargo(folder: &Path, config: &[String], args: &[&str]) -> Command {
    let mut command = Command::new("cargo");
    // (Cargo forgets settings before its command if there are others after it)
    command.current_dir(folder).arg(args[0]);
    config.iter().for_each(|config| _ = command.args(["--config", config]));
    command.args(&args[1..]);
    command
}

/// The files of a repository, also those that are new, sorted.
fn tracked(folder: &Path) -> Result<Vec<String>> {
    let listing = git(folder, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
    let files: std::collections::BTreeSet<&str> = listing.split_terminator('\0').collect();
    Ok(files.into_iter().filter(|file| folder.join(file).is_file()).map(str::to_string).collect())
}

/// What tells one state of something from another.
fn digest(what: impl Hash) -> String {
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The files below a folder with this extension, sorted.
fn files(folder: &Path, extension: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            // (another checkout, such as a worktree, isn't a part of this one)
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

    /// A new and empty folder for one test.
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

    #[test]
    fn help_names_every_tool_once() {
        let all = help(None).unwrap();
        for (purpose, name) in names() {
            let is_there =
                |line: &str| line.starts_with(&format!("to {purpose}:")) && line.split(' ').any(|word| word == name);
            assert_eq!(all.lines().filter(|line| is_there(line)).count(), 1, "{name}");
            let how = help(Some(name)).unwrap();
            assert!(how.lines().all(|line| first(line).trim_end_matches(':') == name), "{how}");
        }
        assert_eq!(all.matches(" worktree").count(), 1);
        assert!(help(Some("nothing")).is_err());
    }
}
