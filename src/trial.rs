//! `trial`: how a program does with an agent that has never seen it. What it guesses wrong is what to improve.
//!
//! `spec/trial/brief.txt` says what the agent is to do, with PLACE for how to call the program. The other files there are
//! what it starts with. The program writes each call and its answer to `FOLDER.calls`, since that file is there.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{Result, near, setup};

const BRIEF: &str = "brief.txt";
/// How many trials are shown next to each other.
const SHOWN: usize = 6;

/// Where the trials of this repository are, and its program.
fn home() -> Result<(PathBuf, PathBuf)> {
    let name = std::env::current_dir()?.file_name().unwrap_or_default().to_os_string();
    Ok((setup::cache()?.join("trials").join(&name), Path::new("target/release").join(name)))
}

fn count(trials: &Path) -> usize {
    (1..).take_while(|n: &usize| trials.join(n.to_string()).exists()).count()
}

/// Gets one ready, with the program as it is now, and gives the words for the agent.
pub fn new() -> Result<String> {
    near::local(&["build", "--release"])?;
    let (trials, program) = home()?;
    ready(Path::new("spec/trial"), &program, &trials)
}

fn ready(spec: &Path, program: &Path, trials: &Path) -> Result<String> {
    let brief = fs::read_to_string(spec.join(BRIEF)).map_err(|e| format!("{}: {e}", spec.join(BRIEF).display()))?;
    let folder = trials.join((count(trials) + 1).to_string());
    let place = folder.join("place");
    fs::create_dir_all(&place)?;
    for file in fs::read_dir(spec)? {
        let file = file?;
        if file.file_name() != BRIEF {
            fs::copy(file.path(), place.join(file.file_name()))?;
        }
    }
    // (what is built later is another program)
    let copy = folder.join(program.file_name().unwrap_or_default());
    fs::copy(program, &copy)?;
    fs::write(folder.join("place.calls"), "")?;
    Ok(brief.replace("PLACE", &format!("{} {}", copy.display(), place.display())))
}

/// How the last ones went, and what went wrong in the last.
pub fn show() -> Result<String> {
    shown(&home()?.0)
}

fn shown(trials: &Path) -> Result<String> {
    let (mut lines, mut wrong) = (Vec::new(), BTreeMap::new());
    let count = count(trials);
    for n in count.saturating_sub(SHOWN)..count {
        let said = fs::read_to_string(trials.join((n + 1).to_string()).join("place.calls"))?;
        let calls;
        (calls, wrong) = read(&said);
        lines.push(format!("{}: {calls} calls, {} errors, {} bytes", n + 1, wrong.values().sum::<usize>(), said.len()));
    }
    lines.extend(wrong.iter().map(|(error, count)| format!("{count} {error}")));
    if lines.is_empty() { Err("no trials yet\nnext: cargo formal trial new".into()) } else { Ok(lines.join("\n")) }
}

/// How many calls there were, and which errors, each with the call before it.
fn read(said: &str) -> (usize, BTreeMap<String, usize>) {
    let (mut calls, mut errors, mut call) = (0, BTreeMap::new(), "");
    for line in said.lines() {
        if let Some(next) = line.strip_prefix("> ") {
            (calls, call) = (calls + 1, next);
        } else if line.starts_with("error: ") {
            *errors.entry(format!("{call} -> {line}")).or_default() += 1;
        }
    }
    (calls, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trials_are_kept_apart_and_counted() -> Result<()> {
        let root = std::env::temp_dir().join(format!("trial-{}", std::process::id()));
        let (spec, trials, program) = (root.join("spec"), root.join("trials"), root.join("shop"));
        fs::create_dir_all(&spec)?;
        assert!(ready(&spec, &program, &trials).is_err() && shown(&trials).is_err());
        for (file, text) in [(spec.join(BRIEF), "use PLACE"), (spec.join("stock"), "tea"), (program.clone(), "")] {
            fs::write(file, text)?;
        }
        let said =
            "> next ann\n# nothing\n> batch a\nb\nadded 1\nerror: no b\n> buy x\nerror: no x\n> buy x\nerror: no x\n";
        for n in 1..=SHOWN + 1 {
            let place = trials.join(format!("{n}/place"));
            let copy = trials.join(format!("{n}/shop"));
            assert_eq!(ready(&spec, &program, &trials)?, format!("use {} {}", copy.display(), place.display()));
            assert!(copy.exists() && fs::read_to_string(place.join("stock"))? == "tea" && !place.join(BRIEF).exists());
            assert_eq!(fs::read_to_string(trials.join(format!("{n}/place.calls")))?, "");
        }
        fs::write(trials.join(format!("{SHOWN}/place.calls")), "> a\nerror: only in another one\n")?;
        fs::write(trials.join(format!("{}/place.calls", SHOWN + 1)), said)?;
        let shown = shown(&trials)?;
        let last = format!(
            "{}: 4 calls, 3 errors, {} bytes\n1 batch a -> error: no b\n2 buy x -> error: no x",
            SHOWN + 1,
            said.len()
        );
        assert!(shown.starts_with("2: 0 calls, 0 errors, 0 bytes\n") && shown.ends_with(&last), "{shown}");
        Ok(fs::remove_dir_all(root)?)
    }
}
