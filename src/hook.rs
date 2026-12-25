use std::path::Path;
use std::process::Command;
use std::time::SystemTime;
use std::{fs, io};

use serde_json::{Value, json};

use crate::fault::{Fault, fault};
use crate::setup::{cache, clean, free_mib};
use crate::{Result, check, docs, enter, record, rules, run, ship, status};

pub const SETTINGS: (&str, &str) = (".claude/settings.json", include_str!("../.claude/settings.json"));

pub fn hook() -> Result<Value> {
    let event: Value = serde_json::from_reader(std::io::stdin())?;
    let (name, input) = (event["hook_event_name"].as_str().unwrap_or_default(), &event["tool_input"]);
    if name == "PreToolUse" {
        return too_long(input).map_or(Ok(Value::Null), Err);
    }
    let folder = match (name, input["file_path"].as_str()) {
        ("PostToolUse", Some(file)) => Path::new(file).parent().unwrap_or(Path::new("/")).to_path_buf(),
        ("Stop", _) if event["stop_hook_active"] == true => return Ok(Value::Null),
        _ => std::env::current_dir()?,
    };
    if enter(&folder).is_err() || !Path::new(docs::SPECS).exists() {
        return Ok(Value::Null);
    }
    record::timed("hook", Path::new("."), || work(name))
}

fn too_long(input: &Value) -> Option<Fault> {
    if input["run_in_background"] == true {
        return None;
    }
    let command = input["command"].as_str().unwrap_or_default();
    let waits = ["formal ship ", "formal ci --work", "gh run watch", "gh pr checks --watch"];
    let fault = match waits.into_iter().find(|wait| command.contains(wait)) {
        Some(wait) => fault!("waits_for_ci", "command": wait.trim()),
        None if input["timeout"].as_f64().is_some_and(|limit| limit > 1000.0 * rules::PATIENCE_SECONDS as f64) => {
            fault!("too_long", "most_seconds": rules::PATIENCE_SECONDS)
        }
        None => return None,
    };
    Some(fault.with("set", json!({"run_in_background":true})))
}

fn work(event: &str) -> Result<Value> {
    match event {
        "SessionStart" => {
            if free_mib()? < rules::MIN_FREE_MIB {
                clean()?;
            }
            keep()?;
            // Claude Code reads the answer of a hook in its own form.
            let said = status()?;
            let more = json!({"hookEventName":event,"additionalContext":said.to_string()});
            return Ok(if said == json!({}) { Value::Null } else { json!({"hookSpecificOutput":more}) });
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
    Ok(Value::Null)
}

fn keep() -> Result<()> {
    let (new, kept) = (cache()?.join(format!("agent-{}", std::process::id())), cache()?.join("agent"));
    fs::copy(std::env::current_exe()?, &new)?;
    fs::File::options().append(true).open(&new)?.set_modified(SystemTime::now())?;
    Ok(fs::rename(new, kept)?)
}

pub fn renew() -> Result<()> {
    let (cache, program) = (cache()?, std::env::current_exe()?);
    let built = fs::metadata(&program).and_then(|about| about.modified());
    let kept = fs::metadata(cache.join("agent")).ok().map(|about| about.modified());
    if replaces(&cache, &program, built, kept)? { keep() } else { Ok(()) }
}

// A copy that is kept in the cache is no newer build, however new its file is.
fn replaces(
    cache: &Path,
    program: &Path,
    built: io::Result<SystemTime>,
    kept: Option<io::Result<SystemTime>>,
) -> io::Result<bool> {
    let Some(kept) = kept else { return Ok(false) };
    Ok(!program.starts_with(cache) && built? > kept?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn what_takes_long_goes_to_the_background() {
        let refused = |input: Value| too_long(&input).is_some();
        assert!(refused(serde_json::json!({"command": "cargo formal ship x"})));
        assert_eq!(
            too_long(&serde_json::json!({"command": "gh run watch"})).unwrap().said["set"]["run_in_background"],
            true
        );
        assert!(refused(serde_json::json!({"command": "cargo test", "timeout": 400_000})));
        assert!(!refused(serde_json::json!({"command": "cargo formal ship x", "run_in_background": true})));
        assert!(!refused(serde_json::json!({"command": "cargo formal check"})));
    }

    #[test]
    fn only_a_newer_build_outside_the_cache_replaces_the_hook_program() -> Result<()> {
        let cache = Path::new("/home/.cache/formal");
        let (inside, outside) = (cache.join("trials/blank/a/1/look"), Path::new("/repo/target/release/formal"));
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let is = |program: &Path, built, kept: Option<u64>| {
            replaces(cache, program, Ok(at(built)), kept.map(|kept| Ok(at(kept))))
        };
        for program in [&*inside, &cache.join("agent")] {
            for built in [1, 2, 3] {
                assert!(!is(program, built, Some(2))?, "{}", program.display());
            }
        }
        assert!(is(outside, 3, Some(2))?);
        assert!(!is(outside, 2, Some(2))? && !is(outside, 1, Some(2))?);
        assert!(!is(outside, 3, None)? && !is(&inside, 3, None)?);
        Ok(())
    }
}
