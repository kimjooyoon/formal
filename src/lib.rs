//! Checks formal specifications, and generates documents and code from them.
//!
//! A repository that uses this has a program of one line, `fn main() -> ExitCode { formal::main() }`,
//! and the alias `cargo formal` for it. `cargo formal help` lists the commands.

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

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "\
cargo formal COMMAND

  status                what is installed and open, and what to do next
  check [--fresh]       prove the specs, run Z3, compare the generated files; --fresh ignores the last result
  attack                break copies of the specs as spec/attacks.txt says, and see that check notices
  gen                   write the documents and the Rust constants that the formal sources define
  setup [--build]       get the provers, AnTT and Z3, once for all repositories; --build makes them from source
  pack                  make the package that setup downloads
  clean [FOLDER]        delete large builds of all repositories that use this tool; FOLDER adds another Cargo project
  test                  check the Rust code: format, clippy, tests
  ship MESSAGE          do all of the above, commit, push to main, and wait for the CI
  try                   test the repositories here that use this one with what is here now
  spread MESSAGE        move those repositories to the commit that is here, and ship each
  new NAME DESCRIPTION  make another repository next to this one, with the same setup
  worktree new NAME     start a branch in its own folder, with the shared provers
  worktree list         the open worktrees
  worktree remove NAME  remove a worktree without uncommitted work; keeps unmerged branches

Exit status: 0 done, 1 failed. A failure says what to run next where there is a fix.";

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[&str]) -> Result<()> {
    if matches!(args, [] | ["help" | "--help" | "-h"]) {
        println!("{HELP}");
        return Ok(());
    }
    let here = std::env::current_dir()?;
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
        ["setup"] => setup::setup(),
        ["setup", "--build"] => setup::build(),
        ["pack"] => setup::pack(),
        ["clean"] => setup::clean(),
        ["clean", folder] => builds::manage(&here.join(folder)).and_then(|()| setup::clean()),
        ["test"] => ship::test(Path::new("."), None),
        ["ship", message] => ship::ship(message),
        ["try"] => ship::try_users(),
        ["spread", message] => ship::spread(message),
        ["new", name, description] => ship::new(name, description),
        ["worktree", "new", name] => worktree::new(name),
        ["worktree", "list"] => worktree::list(),
        ["worktree", "remove", name] => worktree::remove(name),
        _ => Err(format!("unknown command: {}\n\n{HELP}", args.join(" ")).into()),
    }
}

fn status() -> Result<()> {
    println!("branch: {}", output(Command::new("git").args(["branch", "--show-current"]))?);
    println!("uncommitted files: {}", output(Command::new("git").args(["status", "--short"]))?.lines().count());
    println!("free disk: {} MiB", setup::free_mib()?);
    worktree::list()?;
    let large = builds::too_large()?;
    for (target, mib) in &large {
        println!("large build: {} ({mib} MiB, the limit is {})", target.display(), rules::MAX_TARGET_MIB);
    }
    let next = if large.is_empty() { "check" } else { "clean" };
    match setup::installed() {
        Ok(()) => println!("provers: ready\nnext: cargo formal {next}"),
        Err(error) => println!("provers: {error}"),
    }
    Ok(())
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
