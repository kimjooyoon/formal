//! Checks formal specifications, and generates documents and code from them.
//!
//! A repository that uses this has a program of one line, `fn main() -> ExitCode { formal::main() }`,
//! and the alias `cargo formal` for it. `cargo formal help` lists the tools. They answer in JSON.

mod attack;
mod builds;
mod check;
mod docs;
#[rustfmt::skip]
mod rules;
mod setup;
mod ship;
mod worktree;

use std::error::Error;
use std::path::Path;
use std::process::{Command, ExitCode};

use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// One tool per line: what to write, and what it does.
const TOOLS: [(&str, &str); 17] = [
    ("status", "the state of this repository, and what to do next"),
    ("check [--fresh]", "prove the specs, run Z3, compare the generated files; --fresh ignores the last result"),
    ("attack", "break copies of the specs as spec/attacks.txt says, and see that check notices"),
    ("gen", "write the files that the formal sources define"),
    ("test", "check the Rust code: format, clippy, tests"),
    (
        "ship MESSAGE [FOLDER..]",
        "gen, check, attack, test, commit all, push to main, wait for the CI; here or in those repositories, side by side",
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
    ("help", "this list"),
];

/// Prints one JSON object: what was done, or `error`, with the command that helps as `next` if there is one.
pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match dispatch(&args) {
        Ok(done) => {
            println!("{done}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            let error = error.to_string();
            let (error, next) = error.split_once("\nnext: ").unwrap_or((&error, ""));
            println!(
                "{}",
                if next.is_empty() { json!({"error": error}) } else { json!({"error": error, "next": next}) }
            );
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[&str]) -> Result<Value> {
    if matches!(args, [] | ["help"]) {
        return Ok(TOOLS.iter().map(|(call, does)| (call.to_string(), json!(does))).collect());
    }
    let here = std::env::current_dir()?;
    let folders = |list: &[&str]| -> Result<Vec<_>> {
        list.iter()
            .map(|folder| here.join(folder).canonicalize().map_err(|e| format!("{folder}: {e}").into()))
            .collect()
    };
    // Every path below is relative to the root of this worktree.
    if let Ok(root) = std::env::var("FORMAL_ROOT") {
        std::env::set_current_dir(root)?;
    } else {
        std::env::set_current_dir(output(Command::new("git").args(["rev-parse", "--show-toplevel"]))?)?;
        builds::manage(Path::new("."))?;
    }
    match args {
        ["status"] => status(),
        ["check"] => check::check(false),
        ["check", "--fresh"] => check::check(true),
        ["attack"] => attack::attack(),
        ["gen"] => docs::generate(),
        ["test"] => ship::test(Path::new("."), None),
        ["ship", message] => ship::ship(message),
        ["ship", message, list @ ..] => ship::ship_all(message, folders(list)?),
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

fn status() -> Result<Value> {
    let git = |args: &[&str]| output(Command::new("git").args(args));
    let large = builds::too_large()?;
    let large: Vec<_> =
        large.iter().map(|(target, mib)| json!({"folder": target.display().to_string(), "mib": mib})).collect();
    let next = match setup::installed() {
        Err(_) => "setup",
        Ok(()) if !large.is_empty() => "clean",
        Ok(()) => "check",
    };
    Ok(json!({
        "branch": git(&["branch", "--show-current"])?, "uncommitted": git(&["status", "--short"])?.lines().count(),
        "free_mib": setup::free_mib()?, "worktrees": worktree::list()?, "large_builds": large,
        "next": format!("cargo formal {next}"),
    }))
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
            if ![".tools", ".git", "target", rules::WORKTREE_FOLDER].iter().any(|skipped| name == *skipped) {
                found.extend(files(&path, extension)?);
            }
        } else if path.extension().is_some_and(|e| e == extension) {
            found.push(path.strip_prefix(".").unwrap_or(&path).display().to_string());
        }
    }
    found.sort();
    Ok(found)
}
