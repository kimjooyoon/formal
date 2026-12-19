//! Attacks that nobody has to write: small mistakes in the lines of code that changed.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::attack::Attack;
use crate::{Result, output};

/// What can be mistaken for what. (With spaces around it, so that types and arrows stay what they are.)
const MISTAKES: [(&str, &str); 16] = [
    (" < ", " <= "),
    (" <= ", " < "),
    (" > ", " >= "),
    (" >= ", " > "),
    (" == ", " != "),
    (" != ", " == "),
    (" && ", " || "),
    (" || ", " && "),
    (" + ", " - "),
    (" - ", " + "),
    (" * ", " + "),
    (".is_some()", ".is_none()"),
    (".is_empty()", ".is_empty() == false"),
    ("if !", "if "),
    ("true", "false"),
    ("false", "true"),
];

/// Mistakes in what changed since this commit, at most so many, from all over the change.
pub fn since(folder: &Path, commit: &str, most: usize) -> Result<Vec<Attack>> {
    let mut all = Vec::new();
    for (file, hunks) in changed(folder, commit, &["src/*.rs"])? {
        if !file.ends_with("tests.rs") {
            let lines = hunks.into_iter().flat_map(|(from, count)| from..from + count).collect();
            all.extend(mistakes(&file, &fs::read_to_string(folder.join(&file))?, &lines));
        }
    }
    // (evenly, so that no part of the change is left out)
    let (count, step) = (all.len(), all.len().div_ceil(most).max(1));
    let kept = all.into_iter().enumerate().filter(|(at, _)| at % step == 0).map(|(_, attack)| attack).collect();
    if step > 1 {
        eprintln!("{count} mistakes are possible, and every {step}. is tried");
    }
    Ok(kept)
}

/// A file, and for each place that changed the first line and how many there are now.
type Changed = (String, Vec<(usize, usize)>);

/// What changed in these files since this commit: for each, the first line of every place and how many lines it has now.
pub fn changed(folder: &Path, commit: &str, paths: &[&str]) -> Result<Vec<Changed>> {
    let git = |args: &[&str]| output(Command::new("git").arg("-C").arg(folder).args(args));
    let diff = git(&[&["diff", "-U0", "--no-color", "--no-ext-diff", commit, "--"], paths].concat())?;
    let (mut file, mut changed) = (String::new(), Vec::<Changed>::new());
    for line in diff.lines() {
        if line.starts_with("+++ ") {
            // (what is deleted has no lines now)
            file = line.strip_prefix("+++ b/").unwrap_or_default().into();
        } else if let Some((from, count)) = line.strip_prefix("@@ ").and_then(added).filter(|_| !file.is_empty()) {
            match changed.last_mut().filter(|(last, _)| *last == file) {
                Some((_, hunks)) => hunks.push((from, count)),
                None => changed.push((file.clone(), vec![(from, count)])),
            }
        }
    }
    for new in git(&[&["ls-files", "--others", "--exclude-standard", "--"], paths].concat())?.lines() {
        changed.push((new.into(), vec![(1, fs::read_to_string(folder.join(new))?.lines().count())]));
    }
    Ok(changed)
}

/// The first new line and their number, of `-1,2 +3,4 @@`.
fn added(hunk: &str) -> Option<(usize, usize)> {
    let place = hunk.split(' ').find_map(|word| word.strip_prefix('+'))?;
    let (from, count) = place.split_once(',').unwrap_or((place, "1"));
    Some((from.parse().ok()?, count.parse().ok()?))
}

/// The mistakes that can be made in these lines of a file, as far as its own tests.
fn mistakes(file: &str, text: &str, lines: &BTreeSet<usize>) -> Vec<Attack> {
    let mut found = Vec::new();
    let code = text.lines().enumerate().take_while(|(_, line)| *line != "#[cfg(test)]");
    for (at, line) in code.filter(|(at, _)| lines.contains(&(at + 1))) {
        let start = line.trim_start();
        if ["//", "#[", "use ", "pub use ", "mod ", "const ", "pub const "].iter().any(|other| start.starts_with(other))
        {
            continue;
        }
        let mut add = |what: String, new: String| {
            found.push(Attack {
                file: file.into(),
                name: format!("{file}:{} {what}", at + 1),
                at: Some((at, new)),
                ..Attack::default()
            });
        };
        for (right, wrong) in MISTAKES {
            for (place, _) in line.match_indices(right) {
                // (not in a string, and not in a comment after the code)
                let before = &line[..place];
                if before.matches('"').count() % 2 == 0 && !before.contains("//") {
                    let new = format!("{before}{wrong}{}", &line[place + right.len()..]);
                    add(format!("`{}` for `{}`", wrong.trim(), right.trim()), new);
                }
            }
        }
        // A statement that is forgotten.
        let is_whole = ["()", "[]", "{}"].iter().all(|pair| {
            let count = |at: usize| start.matches(&pair[at..=at]).count();
            count(0) == count(1)
        });
        let is_kept = ["let ", "return", "}", ")", ".", "break", "continue"].iter().any(|word| start.starts_with(word));
        if start.ends_with(';') && is_whole && !is_kept {
            add("forgotten".into(), String::new());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistakes_are_made_where_something_changed() {
        let folder = std::env::temp_dir().join(format!("formal-mutants-{}", std::process::id()));
        _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("src")).unwrap();
        let write = |file: &str, text: &str| fs::write(folder.join("src").join(file), text).unwrap();
        let git = |args: &[&str]| output(Command::new("git").arg("-C").arg(&folder).args(args)).unwrap();
        write("a.rs", "a < b\nx\ny\nc < d\n");
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["-c", "user.name=a", "-c", "user.email=a@example.org", "commit", "-q", "-m", "a"]);
        write("a.rs", "a < b\nx == y\ny\nc > d\ne > f\n");
        write("new.rs", "one && two\n");
        write("tests.rs", "a < b\n");
        let names = |most| -> Vec<String> {
            since(&folder, "HEAD", most).unwrap().into_iter().map(|attack| attack.name).collect()
        };
        let wanted = ["a.rs:2 `!=` for `==`", "a.rs:4 `>=` for `>`", "a.rs:5 `>=` for `>`", "new.rs:1 `||` for `&&`"];
        assert_eq!(names(9), wanted.map(|name| format!("src/{name}")));
        assert_eq!(names(2), [0, 2].map(|at| format!("src/{}", wanted[at])));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn mistakes_are_made_only_in_code() {
        let text =
            "// a < b\nlet x = a < b; // c > d\nsay(\"a < b\", !c && d);\nput(\n    e);\n#[cfg(test)]\na == b;\n";
        let all = mistakes("a.rs", text, &(1..=9).collect());
        let seen: Vec<(&str, &str)> =
            all.iter().map(|a| (a.name.as_str(), a.at.as_ref().map_or("", |(_, new)| new.as_str()))).collect();
        let wanted = [
            ("a.rs:2 `<=` for `<`", "let x = a <= b; // c > d"),
            ("a.rs:3 `||` for `&&`", "say(\"a < b\", !c || d);"),
            ("a.rs:3 forgotten", ""),
        ];
        assert_eq!(seen, wanted);
        assert!(mistakes("a.rs", text, &[1, 4].into()).is_empty());
        assert_eq!((added("-1,2 +3,4 @@ fn"), added("-1 +7 @@")), (Some((3, 4)), Some((7, 1))));
        let applied = all[2].apply(text).unwrap();
        assert!(applied.lines().nth(2) == Some("") && applied.lines().count() == text.lines().count());
    }
}
