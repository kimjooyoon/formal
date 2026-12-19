//! Checks formal specifications, and generates documents and code from them.
//!
//! A repository that uses this has a program of one line, `fn main() -> ExitCode { formal::main() }`,
//! and the alias `cargo formal` for it. `cargo formal help` lists the tools. They say only what the caller needs.

mod attack;
mod builds;
mod check;
mod docs;
mod fast;
mod hook;
mod near;
mod record;
#[rustfmt::skip]
mod rules;
mod setup;
mod ship;
mod time;
mod worktree;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// One tool per line: what to write, and what it does.
const TOOLS: [(&str, &str); 22] = [
    ("status", "what isn't as usual here; a session starts with it"),
    ("check [--fresh]", "prove the specs, run Z3, compare the generated files; --fresh ignores the last result"),
    ("attack", "break copies of the specs as spec/attacks.txt says, and see that check notices"),
    ("gen", "write the files that the formal sources define"),
    ("test", "check the Rust code: format, clippy, tests"),
    (
        "ship MESSAGE [FOLDER..]",
        "gen, check, attack, test, commit all, push to main, wait for the CI; here or in those repositories, side by side",
    ),
    (
        "local CARGO..",
        "run Cargo, as in `local test`, with the repositories next to this one as they are now, also unpublished",
    ),
    ("latest", "use what the repositories next to this one have published"),
    (
        "weaken FILE",
        "break copies of the code as FILE says, written like spec/attacks.txt, and see that the tests notice; - reads the input",
    ),
    ("try", "test the repositories here that use this one with what is here now"),
    (
        "spread MESSAGE [FOLDER..]",
        "move those repositories to the commit that is here, and ship them side by side; uncommitted work only in FOLDER.. goes along",
    ),
    ("release MESSAGE [FOLDER..]", "try, ship and spread"),
    ("new NAME DESCRIPTION", "make another repository next to this one, with the same setup; publishes nothing"),
    ("setup [--build]", "get the provers, once for all repositories; --build makes them from source"),
    ("pack", "make the package that setup downloads"),
    ("clean [FOLDER]", "delete large builds of all repositories that use this tool; FOLDER adds another Cargo project"),
    ("worktree new NAME", "a branch in its own folder, with the shared provers"),
    ("worktree list", "the open worktrees"),
    ("worktree remove NAME", "remove a worktree without uncommitted work; keeps an unmerged branch"),
    ("time [SESSION]", "where the time of an agent's session went, and that of these tools"),
    ("hook", "for Claude Code, which runs it by itself"),
    ("help", "this list"),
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
    if matches!(args, [] | ["help"]) {
        return Ok(TOOLS.map(|(call, does)| format!("{call}: {does}")).join("\n"));
    }
    let here = std::env::current_dir()?;
    let folders = |list: &[&str]| -> Result<Vec<_>> {
        list.iter()
            .map(|folder| here.join(folder).canonicalize().map_err(|e| format!("{folder}: {e}").into()))
            .collect()
    };
    if args == ["hook"] {
        return hook::hook();
    }
    if !TOOLS.iter().any(|(call, _)| call.split(' ').next() == Some(args[0])) {
        fast::run(args[0], &args[1..])?;
    }
    enter(&here)?;
    let work = || run_tool(args, &here, &folders);
    if args[0] == "time" { work() } else { record::timed(args[0], Path::new("."), work) }
}

/// Goes to the root of the worktree that holds this folder. All paths are relative to it.
fn enter(folder: &Path) -> Result<()> {
    if let Ok(root) = std::env::var("FORMAL_ROOT") {
        return Ok(std::env::set_current_dir(root)?);
    }
    let mut root = Command::new("git");
    std::env::set_current_dir(output(root.arg("-C").arg(folder).args(["rev-parse", "--show-toplevel"]))?)?;
    builds::manage(Path::new("."))
}

fn run_tool(args: &[&str], here: &Path, folders: &dyn Fn(&[&str]) -> Result<Vec<PathBuf>>) -> Result<String> {
    match args {
        ["status"] => status(),
        ["time"] => time::time(None),
        ["time", file] => time::time(Some(&here.join(file))),
        ["check"] => check::check(false),
        ["check", "--fresh"] => check::check(true),
        ["attack"] => attack::attack(),
        ["gen"] => docs::generate(),
        ["test"] => ship::test(Path::new("."), &[]),
        ["ship", message] => ship::ship(message),
        ["ship", message, list @ ..] => ship::ship_all(message, folders(list)?),
        ["local", cargo @ ..] if !cargo.is_empty() => near::local(cargo),
        ["latest"] => near::latest(),
        ["weaken", "-"] => attack::weaken(&std::io::read_to_string(std::io::stdin())?),
        ["weaken", file] => attack::weaken(&std::fs::read_to_string(here.join(file))?),
        ["try"] => ship::try_users(),
        ["spread", message, with @ ..] => ship::spread(message, &folders(with)?),
        ["release", message, with @ ..] => ship::release(message, &folders(with)?),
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
    let git = |args: &[&str]| output(Command::new("git").args(args));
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

/// Runs a command that has to succeed, and shows what it prints.
fn run(command: &mut Command) -> Result<()> {
    let status = command.status().map_err(|e| format!("{command:?}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{command:?}: {status}").into()) }
}

/// What a command that has to succeed prints, without the last line break.
fn output(command: &mut Command) -> Result<String> {
    let output = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{command:?}: {}", String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_string())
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
