//! `attack`: does `check` notice when the specifications are made wrong?
//!
//! Each attack in `spec/attacks.txt` changes one file in its own copy of the repository,
//! under `target/`, and `check` has to fail there. They run side by side, and AnTT takes
//! what an attack leaves unchanged from its cache:
//!
//! ```text
//! attack spec/antt/src/Ledger.antt: mint tokens at the end of a season
//! - { granted = 0 }
//! + { granted = a.granted + 1 }
//! ```
//!
//! The first place that has the text after `-` gets the text after `+`. Without
//! `-`, the text goes to the end of the file.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::{fs, iter, thread};

use crate::{Result, output};

const ATTACKS: &str = "spec/attacks.txt";

#[derive(Default)]
struct Attack {
    file: String,
    name: String,
    old: Vec<String>,
    new: Vec<String>,
}

impl Attack {
    fn apply(&self, text: &str) -> Result<String> {
        let (old, new) = (self.old.join("\n"), self.new.join("\n"));
        if old.is_empty() {
            return Ok(format!("{text}\n{new}\n"));
        }
        if !text.contains(&old) || old == new {
            return Err(format!("{ATTACKS}: {}: {} doesn't have the text to replace", self.name, self.file).into());
        }
        Ok(text.replacen(&old, &new, 1))
    }
}

fn read() -> Result<Vec<Attack>> {
    let mut attacks: Vec<Attack> = Vec::new();
    for line in fs::read_to_string(ATTACKS).map_err(|e| format!("{ATTACKS}: {e}"))?.lines() {
        if let Some((file, name)) = line.strip_prefix("attack ").and_then(|rest| rest.split_once(": ")) {
            attacks.push(Attack { file: file.into(), name: name.into(), ..Attack::default() });
        } else if let (Some(attack), Some((sign, text))) = (attacks.last_mut(), line.split_once(' ')) {
            match sign {
                "-" => attack.old.push(text.into()),
                "+" => attack.new.push(text.into()),
                _ => return Err(format!("{ATTACKS}: what is this? {line}").into()),
            }
        }
    }
    Ok(attacks)
}

/// What `check` says of a copy of these files.
fn check(folder: &Path, files: &[(String, Vec<u8>)]) -> Result<Output> {
    for (file, text) in files {
        let path = folder.join(file);
        fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        fs::write(path, text)?;
    }
    Ok(Command::new(std::env::current_exe()?).arg("check").env("FORMAL_ROOT", folder).output()?)
}

pub fn attack() -> Result<()> {
    let copies = std::env::current_dir()?.join("target/attack");
    if copies.exists() {
        fs::remove_dir_all(&copies)?;
    }
    let tracked = output(Command::new("git").args(["ls-files", "--cached", "--others", "--exclude-standard"]))?;
    let tracked = tracked.lines().filter(|file| Path::new(file).is_file());
    let files = tracked.map(|file| Ok((file.to_string(), fs::read(file)?))).collect::<Result<Vec<_>>>()?;

    let before = check(&copies.join("none"), &files)?;
    if !before.status.success() {
        let why = String::from_utf8_lossy(&before.stderr);
        return Err(format!("the specifications don't hold as they are\n{}", why.trim_end()).into());
    }
    let attacks = read()?;
    let is_caught = |at: usize| -> Result<bool> {
        let attack: &Attack = &attacks[at];
        let mut files = files.clone();
        let (_, text) = files.iter_mut().find(|(file, _)| *file == attack.file).ok_or(format!("no {}", attack.file))?;
        *text = attack.apply(std::str::from_utf8(text)?)?.into_bytes();
        Ok(!check(&copies.join(at.to_string()), &files)?.status.success())
    };
    let next = AtomicUsize::new(0);
    let work = || {
        let mine = iter::repeat_with(|| next.fetch_add(1, Relaxed)).take_while(|at| *at < attacks.len());
        mine.map(|at| (at, is_caught(at).map_err(|e| e.to_string()))).collect::<Vec<_>>()
    };
    let mut results: Vec<_> = thread::scope(|scope| {
        let workers = thread::available_parallelism().map_or(1, |n| n.get());
        let workers: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("no panic")).collect()
    });
    results.sort_by_key(|(at, _)| *at);
    let mut missed = Vec::new();
    for (at, caught) in results {
        let (name, caught) = (attacks[at].name.as_str(), caught?);
        println!("{} {name}", if caught { "caught" } else { "MISSED" });
        if !caught {
            missed.push(name);
        }
    }
    if missed.is_empty() {
        println!("ok: {} attacks caught", attacks.len());
        return Ok(());
    }
    Err(format!("{} attacks got through: {}", missed.len(), missed.join(", ")).into())
}
