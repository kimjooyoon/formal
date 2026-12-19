//! `hook`: what Claude Code runs by itself, as `.claude/settings.json` says. It is silent unless there is something
//! to do, so that an agent neither calls the checks nor reads that they passed.
//!
//! - When a session starts: what isn't as usual here. If the disk is nearly full, large builds are deleted first.
//! - After a file was edited: the generated files are written again, and the specifications checked.
//! - Before the agent stops: the same, with the code formatted and its tests run. What is wrong goes back to it, once.

use std::io::{Read, stdin};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use crate::setup::{clean, free_mib};
use crate::{Result, check, docs, rules, run, ship, status};

/// Where the hooks are written down, and what stands there unless a repository has its own.
pub const SETTINGS: (&str, &str) = (".claude/settings.json", include_str!("../.claude/settings.json"));

/// Gives what the agent has to know, or nothing. An error goes to it as well.
pub fn hook() -> Result<String> {
    let mut event = String::new();
    stdin().read_to_string(&mut event)?;
    let event: Value = serde_json::from_str(&event)?;
    let here = std::env::current_dir()?;
    match event["hook_event_name"].as_str() {
        Some("SessionStart") => {
            if free_mib()? < rules::MIN_FREE_MIB {
                clean()?;
            }
            return status();
        }
        Some("PostToolUse") => {
            let file = event["tool_input"]["file_path"].as_str().unwrap_or_default();
            if !Path::new(file).starts_with(&here) {
                return Ok(String::new());
            }
            docs::generate()?;
            check::check(false)?;
        }
        // (the second time, the agent has seen it and stops all the same)
        Some("Stop") if event["stop_hook_active"] != true => {
            docs::generate()?;
            check::check(false)?;
            run(Command::new("cargo").arg("fmt"))?;
            ship::test(&here, None)?;
        }
        _ => {}
    }
    Ok(String::new())
}
