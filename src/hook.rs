use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use serde_json::Value;

use crate::setup::{cache, clean, free_mib};
use crate::{Result, check, docs, enter, record, rules, run, ship, status, time};

pub const SETTINGS: (&str, &str) = (".claude/settings.json", include_str!("../.claude/settings.json"));

pub fn hook() -> Result<String> {
    let event: Value = serde_json::from_reader(std::io::stdin())?;
    let (name, input) = (event["hook_event_name"].as_str().unwrap_or_default(), &event["tool_input"]);
    if name == "PreToolUse" {
        return time::too_long(input).map_or(Ok(String::new()), |reason| Err(reason.into()));
    }
    let folder = match (name, input["file_path"].as_str()) {
        ("PostToolUse", Some(file)) => Path::new(file).parent().unwrap_or(Path::new("/")).to_path_buf(),
        ("Stop", _) if event["stop_hook_active"] == true => return Ok(String::new()),
        _ => std::env::current_dir()?,
    };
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
        "PostToolUse" | "Stop" => {
            docs::generate()?;
            check::check(false)?;
            if event == "Stop" {
                run(Command::new("cargo").arg("fmt"))?;
                ship::test(Path::new("."), &[])?;
            }
        }
        _ => {}
    }
    Ok(String::new())
}

fn keep() -> Result<()> {
    let (new, kept) = (cache()?.join(format!("agent-{}", std::process::id())), cache()?.join("agent"));
    fs::copy(std::env::current_exe()?, &new)?;
    fs::File::options().append(true).open(&new)?.set_modified(SystemTime::now())?;
    Ok(fs::rename(new, kept)?)
}

pub fn renew() -> Result<()> {
    let (cache, program) = (cache()?, std::env::current_exe()?);
    let Ok(kept) = fs::metadata(cache.join("agent")) else { return Ok(()) };
    if program.starts_with(&cache) || fs::metadata(&program)?.modified()? <= kept.modified()? {
        return Ok(());
    }
    keep()
}
