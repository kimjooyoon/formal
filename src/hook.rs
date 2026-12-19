//! `hook`: what Claude Code runs by itself, as `.claude/settings.json` says. It is silent unless there is something
//! to do, so that an agent neither calls the checks nor reads that they passed.
//!
//! - When a session starts: what isn't as usual here. If the disk is nearly full, large builds are deleted first.
//! - Before a command that takes long: an agent waits for it only if it has nothing else to do.
//! - After a file was edited: the generated files are written again, and the specifications checked.
//! - Before the agent stops: the same, with the code formatted and its tests run. What is wrong goes back to it, once.

use std::fs;
use std::io::{Read, stdin};
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use serde_json::Value;

use crate::setup::{cache, clean, free_mib};
use crate::{Result, check, docs, enter, record, rules, run, ship, status, time};

/// Where the hooks are written down, and what stands there unless a repository has its own.
pub const SETTINGS: (&str, &str) = (".claude/settings.json", include_str!("../.claude/settings.json"));

/// Gives what the agent has to know, or nothing. An error goes to it as well.
pub fn hook() -> Result<String> {
    let mut event = String::new();
    stdin().read_to_string(&mut event)?;
    let event: Value = serde_json::from_str(&event)?;
    let (name, input) = (event["hook_event_name"].as_str().unwrap_or_default(), &event["tool_input"]);
    if name == "PreToolUse" {
        return time::too_long(input).map_or(Ok(String::new()), |reason| Err(reason.into()));
    }
    // (the second time, the agent has seen what is wrong and stops all the same)
    let folder = match (name, input["file_path"].as_str()) {
        ("PostToolUse", Some(file)) => Path::new(file).parent().unwrap_or(Path::new("/")).to_path_buf(),
        ("Stop", _) if event["stop_hook_active"] == true => return Ok(String::new()),
        _ => std::env::current_dir()?,
    };
    // What belongs to no repository with specifications is none of this tool's business.
    if enter(&folder).is_err() || !Path::new(docs::SPECS).exists() {
        return Ok(String::new());
    }
    record::timed("hook", Path::new("."), || work(name))
}

fn work(event: &str) -> Result<String> {
    match event {
        "SessionStart" => {
            if free_mib()? < rules::MIN_FREE_MIB {
                clean()?;
            }
            keep()?;
            return status();
        }
        "PostToolUse" => {
            docs::generate()?;
            check::check(false)?;
        }
        "Stop" => {
            docs::generate()?;
            check::check(false)?;
            run(Command::new("cargo").arg("fmt"))?;
            ship::test(Path::new("."), &[])?;
        }
        _ => {}
    }
    Ok(String::new())
}

/// Keeps this program where the other hooks start it. Cargo takes ten times as long to start it, and can't while
/// its code has an error.
fn keep() -> Result<()> {
    let (new, kept) = (cache()?.join(format!("agent-{}", std::process::id())), cache()?.join("agent"));
    fs::copy(std::env::current_exe()?, &new)?;
    // (a copy can have the time of the original)
    fs::File::options().append(true).open(&new)?.set_modified(SystemTime::now())?;
    Ok(fs::rename(new, kept)?)
}

/// Keeps this program instead, if it was built after the kept one. Where no session ever started, nothing is kept.
pub fn renew() -> Result<()> {
    let Ok(kept) = fs::metadata(cache()?.join("agent")) else { return Ok(()) };
    if fs::metadata(std::env::current_exe()?)?.modified()? > kept.modified()? { keep() } else { Ok(()) }
}
