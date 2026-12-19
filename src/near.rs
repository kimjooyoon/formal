//! Work on several repositories at once: `local` and `latest` take what this one uses from the folders next to it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, output, ship};

/// The packages of `Cargo.lock` whose repository is next to this one, with their addresses. This tool isn't among them.
fn near() -> Result<BTreeMap<String, (String, PathBuf)>> {
    let mut git = Command::new("git");
    let shared = output(git.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?;
    // (in a worktree too, this is the folder of the main checkout)
    let around = Path::new(&shared).parent().and_then(Path::parent).ok_or("no folder around this one")?;
    let lock = fs::read_to_string("Cargo.lock")?;
    let is_near = |(name, (address, _)): (String, (String, String))| {
        let folder = around.join(&name);
        (name != env!("CARGO_PKG_NAME") && folder.join("Cargo.toml").is_file()).then_some((name, (address, folder)))
    };
    Ok(ship::sources(&lock).into_iter().filter_map(is_near).collect())
}

/// Runs Cargo with the neighbours as they are on this computer, and leaves `Cargo.lock` as it was.
pub fn local(args: &[&str]) -> Result<String> {
    let patch = |(name, (address, folder)): (&String, &(String, PathBuf))| {
        format!("patch.{address:?}.{name}.path={:?}", folder.display().to_string())
    };
    let near = near()?;
    let before = fs::read("Cargo.lock")?;
    let result = ship::cargo(Path::new("."), &near.iter().map(patch).collect::<Vec<_>>(), args);
    fs::write("Cargo.lock", before)?;
    result.map(|done| format!("ok: {done}, with {}", near.into_keys().collect::<Vec<_>>().join(" ")))
}

/// Moves this repository to what its neighbours have published.
pub fn latest() -> Result<String> {
    let mut wanted = BTreeMap::new();
    for (name, (_, folder)) in near()? {
        ship::git(&folder, &["fetch", "-q", "origin"])?;
        wanted.insert(name, ship::git(&folder, &["rev-parse", "origin/HEAD"])?);
    }
    ship::update(Path::new("."), &wanted)?;
    Ok(format!(
        "ok: {}",
        wanted.iter().map(|(name, commit)| format!("{name} {}", &commit[..7])).collect::<Vec<_>>().join(", ")
    ))
}
