//! `time`: where the time of an agent's session went, from what Claude Code writes down of it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{Result, record, rules};

struct Call {
    start: f64,
    end: f64,
    failed: bool,
    does: String,
}

/// Reads this session file, or else the newest one of this folder or of one above it.
pub fn time(file: Option<&Path>) -> Result<String> {
    let file = file.map_or_else(newest, |file| Ok(file.to_path_buf()))?;
    let session = report(&fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?)?;
    Ok(format!("{session}\nthe tools:\n{}", record::most(8)?.join("\n")))
}

fn newest() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME")?).join(".claude/projects");
    for folder in std::env::current_dir()?.ancestors() {
        let name = folder.to_string_lossy().replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let Ok(files) = fs::read_dir(home.join(name)) else { continue };
        let files =
            files.flatten().map(|file| file.path()).filter(|path| path.extension().is_some_and(|e| e == "jsonl"));
        if let Some(file) = files.max_by_key(|path| path.metadata().and_then(|about| about.modified()).ok()) {
            return Ok(file);
        }
    }
    Err("there is no session of this folder: cargo formal time FILE".into())
}

fn report(lines: &str) -> Result<String> {
    let (mut open, mut calls): (HashMap<String, Call>, Vec<Call>) = Default::default();
    let (mut last, mut total) = (None, 0.0);
    for line in lines.lines() {
        let Ok(line) = serde_json::from_str::<Value>(line) else { continue };
        if !matches!(line["type"].as_str(), Some("assistant" | "user")) || line["isSidechain"] == true {
            continue;
        }
        let Some(now) = line["timestamp"].as_str().and_then(seconds) else { continue };
        let parts = line["message"]["content"].as_array().map_or(&[][..], Vec::as_slice);
        let is_answer = parts.iter().any(|part| part["type"] == "tool_result");
        // (until the user writes, nobody works)
        if line["type"] == "assistant" || is_answer {
            total += now - last.unwrap_or(now);
        }
        last = Some(now);
        for part in parts {
            let id = |name: &str| part[name].as_str().unwrap_or_default().to_string();
            if part["type"] == "tool_use" {
                let does = part["input"]["description"].as_str().or(part["name"].as_str()).unwrap_or_default().into();
                open.insert(id("id"), Call { start: now, end: now, failed: false, does });
            } else if let Some(call) = open.remove(&id("tool_use_id")) {
                calls.push(Call { end: now, failed: part["is_error"] == true, ..call });
            }
        }
    }
    let long = |call: &Call| call.end - call.start;
    // Calls that ran side by side count once.
    calls.sort_by(|a, b| a.start.total_cmp(&b.start));
    let (mut waited, mut until) = (0.0, 0.0f64);
    for call in &calls {
        waited += (call.end - until.max(call.start)).max(0.0);
        until = until.max(call.end);
    }
    let sum = |wanted: &dyn Fn(&&Call) -> bool| {
        let found: Vec<&Call> = calls.iter().filter(wanted).collect();
        (found.len(), found.into_iter().map(long).sum::<f64>())
    };
    let (slow, slow_time) = sum(&|call| long(call) > rules::PATIENCE_SECONDS as f64);
    let (failed, failed_time) = sum(&|call| call.failed);
    let mut said = vec![
        format!(
            "{total:.0} s of work: {waited:.0} s waiting for {} calls, {:.0} s thinking",
            calls.len(),
            total - waited
        ),
        format!("{slow} calls over {} s: {slow_time:.0} s", rules::PATIENCE_SECONDS),
        format!("{failed} failed calls: {failed_time:.0} s"),
    ];
    calls.sort_by(|a, b| long(b).total_cmp(&long(a)));
    said.extend(calls.iter().take(5).map(|call| format!("{:.0} s: {}", long(call), call.does)));
    Ok(said.join("\n"))
}

/// The seconds since 1970 of a time like `2026-12-19T07:50:53.280Z`.
fn seconds(time: &str) -> Option<f64> {
    let (date, clock) = time.strip_suffix('Z')?.split_once('T')?;
    let numbers = |text: &str, by| text.split(by).map(|n: &str| n.parse::<f64>().ok()).collect::<Option<Vec<_>>>();
    let [year, month, day] = numbers(date, '-')?[..] else { return None };
    let [hour, minute, second] = numbers(clock, ':')?[..] else { return None };
    // (the year starts in March, so that the leap day is its last)
    let (year, month) = if month > 2.0 { (year, month - 3.0) } else { (year - 1.0, month + 9.0) };
    let leaps = (year / 4.0).floor() - (year / 100.0).floor() + (year / 400.0).floor();
    let days = 365.0 * year + leaps + ((153.0 * month + 2.0) / 5.0).floor() + day - 719_469.0;
    Some(((days * 24.0 + hour) * 60.0 + minute) * 60.0 + second)
}

/// Why this call of the shell should run in the background, if it should: an agent can work on meanwhile.
pub fn too_long(input: &Value) -> Option<String> {
    if input["run_in_background"] == true {
        return None;
    }
    let command = input["command"].as_str().unwrap_or_default();
    let ours = ["ship", "release", "spread", "try"].map(|name| format!("formal {name} "));
    let waits = ours.iter().map(String::as_str).chain(["gh run watch", "gh pr checks --watch"]);
    let reason = match waits.into_iter().find(|wait| command.contains(wait)) {
        Some(wait) => format!("`{}` waits for a CI", wait.trim()),
        None if input["timeout"].as_f64().is_some_and(|limit| limit > 1000.0 * rules::PATIENCE_SECONDS as f64) => {
            format!("it may take over {} s", rules::PATIENCE_SECONDS)
        }
        None => return None,
    };
    Some(format!("{reason}: use run_in_background, and go on with something else meanwhile"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn time_is_counted_once() {
        assert_eq!(seconds("1970-01-01T00:00:01.5Z"), Some(1.5));
        assert_eq!(seconds("2024-02-29T00:00:00Z"), Some(1_709_164_800.0));
        assert_eq!(seconds("2024-03-01T00:00:00Z"), Some(1_709_251_200.0));
        let line = |kind: &str, at: u32, part: Value| {
            let time = format!("2026-12-19T00:{:02}:{:02}Z", at / 60, at % 60);
            json!({"type": kind, "timestamp": time, "message": {"content": [part]}}).to_string()
        };
        let call = |at, id: &str| line("assistant", at, json!({"type": "tool_use", "id": id, "name": id}));
        let answer =
            |at, id: &str, bad| line("user", at, json!({"type": "tool_result", "tool_use_id": id, "is_error": bad}));
        let text = |at| line("user", at, json!({"type": "text"}));
        // Two calls at once, then the user is away for five minutes.
        let session = [
            text(0),
            call(10, "a"),
            call(10, "b"),
            answer(60, "b", true),
            answer(110, "a", false),
            text(410),
            call(420, "c"),
        ];
        let said = report(&session.join("\n")).unwrap();
        assert!(said.starts_with("120 s of work: 100 s waiting for 2 calls, 20 s thinking\n"), "{said}");
        assert!(said.contains("1 failed calls: 50 s\n100 s: a"), "{said}");
    }

    #[test]
    fn what_takes_long_goes_to_the_background() {
        let refused = |input: Value| too_long(&input).is_some();
        assert!(refused(json!({"command": "cargo formal ship x"})));
        assert!(refused(json!({"command": "cargo test", "timeout": 400_000})));
        assert!(!refused(json!({"command": "cargo formal ship x", "run_in_background": true})));
        assert!(!refused(json!({"command": "cargo formal check"})));
    }
}
