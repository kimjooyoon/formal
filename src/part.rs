use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::fault::fault;
use crate::{Result, output, ship};

// To link and start a target takes as long as to compile that much code: 4 s for each of wtn's 25 smaller ones.
const LINKED: u64 = 150 << 10;

// One of several machines that do a work together: the first of three is 0/3, as GitHub counts the jobs of a matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    at: usize,
    of: usize,
}

impl Part {
    pub fn read(text: &str) -> Result<Part> {
        let part = text.split_once('/').and_then(|(at, of)| Some(Part { at: at.parse().ok()?, of: of.parse().ok()? }));
        part.filter(|part| part.at < part.of).ok_or_else(|| fault!("bad_part", "part": text, "form": "AT/OF"))
    }

    pub fn has(&self, at: usize) -> bool {
        at % self.of == self.at
    }
}

// What Cargo tests on its own, and about how much code is compiled for it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    bytes: u64,
    args: Vec<String>,
}

fn targets(folder: &Path) -> Result<Vec<Target>> {
    let args = ["metadata", "--no-deps", "--format-version", "1"];
    let about: Value = serde_json::from_str(&output(Command::new("cargo").current_dir(folder).args(args))?)?;
    let manifest = folder.canonicalize()?.join("Cargo.toml");
    let packages = about["packages"].as_array().ok_or(fault!("cargo_metadata", "missing": "packages"))?;
    let package = packages.iter().find(|package| package["manifest_path"] == manifest.display().to_string());
    let mut targets = Vec::new();
    let found = package.and_then(|package| package["targets"].as_array());
    for target in found.ok_or(fault!("cargo_metadata", "missing": "targets"))? {
        let (kind, name) =
            (target["kind"][0].as_str().unwrap_or_default(), target["name"].as_str().unwrap_or_default());
        let code = Path::new(target["src_path"].as_str().unwrap_or_default());
        if kind == "custom-build" {
            continue;
        }
        // Also a library whose tests are switched off has its documents tested.
        if target["doctest"] == true {
            targets.push(Target { bytes: 0, args: vec!["--doc".into()] });
        }
        if target["test"] != true {
            continue;
        }
        let args = match kind {
            "bin" | "test" | "example" | "bench" => vec![format!("--{kind}"), name.to_string()],
            _ => vec!["--lib".to_string()],
        };
        // A folder of its own holds the modules of a target.
        let is_whole = code.file_stem().is_some_and(|stem| stem == "main" || stem == "lib");
        let bytes = if is_whole { size(code.parent().ok_or(fault!("no_folder"))?) } else { size(code) };
        targets.push(Target { bytes: bytes + LINKED, args });
    }
    Ok(targets)
}

fn size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else { return fs::metadata(path).map_or(0, |about| about.len()) };
    entries.flatten().map(|entry| size(&entry.path())).sum()
}

// The largest first, each to the part that has the least: the same on every machine.
fn spread(mut targets: Vec<Target>, of: usize) -> Vec<Vec<Target>> {
    targets.sort_by(|a, b| b.cmp(a));
    let mut parts = vec![(0, Vec::new()); of];
    for target in targets {
        let least = (0..of).min_by_key(|at| (parts[*at].0, *at)).expect("a part");
        parts[least].0 += target.bytes;
        parts[least].1.push(target);
    }
    parts.into_iter().map(|(_, targets)| targets).collect()
}

pub fn test(folder: &Path, part: Part) -> Result<Value> {
    let mine = spread(targets(folder)?, part.of).swap_remove(part.at);
    let (documents, code): (Vec<Target>, Vec<Target>) =
        mine.into_iter().partition(|target| target.args == ["--doc".to_string()]);
    let mut said = Vec::new();
    for targets in [code, documents] {
        if targets.is_empty() {
            continue;
        }
        let chosen: BTreeSet<String> = targets.iter().map(|target| target.args.join(" ")).collect();
        let args =
            ship::TEST.into_iter().chain(targets.iter().flat_map(|target| target.args.iter().map(String::as_str)));
        let mut done = ship::cargo(folder, &[], &args.collect::<Vec<_>>())?;
        done["targets"] = json!(chosen);
        said.push(done);
    }
    Ok(json!({"ok":true,"ran":said}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_target_is_in_exactly_one_part() {
        let mut all: Vec<Target> =
            [90, 10, 40, 40, 5].iter().map(|n| Target { bytes: *n, args: vec![format!("--test {n}")] }).collect();
        all[3].args = vec!["--lib".into()];
        for of in 1..8 {
            let parts = spread(all.clone(), of);
            assert_eq!(parts, spread(all.iter().rev().cloned().collect(), of), "in whatever order Cargo names them");
            let mut found = parts.concat();
            found.sort();
            let mut wanted = all.clone();
            wanted.sort();
            assert_eq!((parts.len(), found), (of, wanted));
        }
        let most = spread(all, 2).iter().map(|part| part.iter().map(|target| target.bytes).sum()).max();
        assert_eq!(most, Some(95));
    }

    #[test]
    fn a_part_is_one_of_all() {
        assert_eq!(Part::read("0/3").unwrap(), Part { at: 0, of: 3 });
        for wrong in ["3/3", "1", "0/0", "-1/2", "a/b", ""] {
            assert!(Part::read(wrong).is_err(), "{wrong}");
        }
        let has = |at: usize| (0..3).filter(|part| Part { at: *part, of: 3 }.has(at)).count();
        assert!((0..10).all(|at| has(at) == 1));
    }

    #[test]
    fn this_package_has_all_its_targets() {
        let args: Vec<String> =
            targets(Path::new(".")).unwrap().into_iter().map(|target| target.args.join(" ")).collect();
        for wanted in ["--lib", "--bin formal", "--doc", "--test action", "--test query"] {
            assert_eq!(args.iter().filter(|args| *args == wanted).count(), 1, "{wanted}: {args:?}");
        }
    }

    // Without `[lib] test`, a library is still tested by its documents. Examples and benches are only built.
    #[test]
    fn the_parts_test_what_cargo_tests() {
        let folder = crate::tests::folder("parts");
        let manifest = "[package]\nname = \"parted\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[lib]\ntest = false\n";
        let test = "#[test]\nfn one() {}\n";
        for (file, text) in [
            ("Cargo.toml", manifest),
            ("build.rs", "fn main() {}\n"),
            ("src/lib.rs", "/// ```\n/// assert!(true);\n/// ```\npub fn documented() {}\n"),
            ("src/main.rs", "fn main() {}\n"),
            ("tests/a.rs", test),
            ("tests/b/main.rs", "mod more;\n"),
            ("tests/b/more.rs", test),
            ("examples/e.rs", "fn main() {}\n"),
            ("benches/c.rs", "fn main() {}\n"),
        ] {
            crate::write(&folder.join(file), text).unwrap();
        }
        let found = targets(&folder).unwrap();
        let bytes = |args: &str| found.iter().find(|target| target.args.join(" ") == args).unwrap().bytes - LINKED;
        assert_eq!(bytes("--test a"), test.len() as u64, "a file alone");
        assert_eq!(bytes("--test b"), ("mod more;\n".len() + test.len()) as u64, "with the modules in its folder");

        let ran = |part: &str| test_of(&folder, part)["ran"].as_array().unwrap().clone();
        let all = ran("0/1");
        let targets: Vec<&Value> = all.iter().map(|one| &one["targets"]).collect();
        assert_eq!(targets, [&json!(["--bin parted", "--test a", "--test b"]), &json!(["--doc"])]);
        assert!(all[0]["compiled"].as_array().unwrap().contains(&json!("parted")), "{all:?}");
        assert!(ran("7/8").is_empty(), "nothing is left for this part, so Cargo isn't asked for all");
        crate::write(&folder.join("src/main.rs"), "fn  main() {}\n").unwrap();
        for lint in [ship::lint_alone(&folder), ship::test(&folder, &[])] {
            let said = lint.unwrap_err().said;
            assert_eq!(said["argv"], json!(["fmt", "--check"]), "{said}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    fn test_of(folder: &Path, part: &str) -> Value {
        test(folder, Part::read(part).unwrap()).unwrap()
    }
}
