//! `attack`: does `check` notice when the specifications are made wrong?
//!
//! Each attack in `spec/attacks.txt` changes one file in a copy of the repository,
//! under `target/`, and `check` has to fail there:
//!
//! ```text
//! attack spec/antt/src/Ledger.antt: mint tokens at the end of a season
//! - { granted = 0 }
//! + { granted = a.granted + 1 }
//! ```
//!
//! The first place that has the text after `-` gets the text after `+`. Without
//! `-`, the text goes to the end of the file.

use std::fs;
use std::path::Path;
use std::process::Command;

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

pub fn attack() -> Result<()> {
    let root = std::env::current_dir()?;
    let copy = root.join("target/attack");
    let tool = std::env::current_exe()?;
    let write = |file: &str, text: &[u8]| -> Result<()> {
        let path = copy.join(file);
        fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        Ok(fs::write(path, text)?)
    };
    if copy.exists() {
        fs::remove_dir_all(&copy)?;
    }
    let tracked = output(Command::new("git").args(["ls-files", "--cached", "--others", "--exclude-standard"]))?;
    for file in tracked.lines().filter(|file| Path::new(file).is_file()) {
        write(file, &fs::read(file)?)?;
    }
    let check = || Command::new(&tool).args(["check", "--fresh"]).env("FORMAL_ROOT", &copy).output();

    let before = check()?;
    if !before.status.success() {
        let why = String::from_utf8_lossy(&before.stderr);
        return Err(format!("the specifications don't hold as they are\n{}", why.trim_end()).into());
    }
    let attacks = read()?;
    let mut missed = Vec::new();
    for attack in &attacks {
        let text = fs::read_to_string(&attack.file)?;
        write(&attack.file, attack.apply(&text)?.as_bytes())?;
        let caught = !check()?.status.success();
        write(&attack.file, text.as_bytes())?;
        println!("{} {}", if caught { "caught" } else { "MISSED" }, attack.name);
        if !caught {
            missed.push(attack.name.as_str());
        }
    }
    if missed.is_empty() {
        println!("ok: {} attacks caught", attacks.len());
        return Ok(());
    }
    Err(format!("{} attacks got through: {}", missed.len(), missed.join(", ")).into())
}
