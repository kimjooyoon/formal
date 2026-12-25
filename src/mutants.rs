use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::attack::Attack;
use crate::{Result, git};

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

pub fn since(folder: &Path, commit: &str, most: usize) -> Result<Vec<Attack>> {
    let mut all = Vec::new();
    for (file, hunks) in changed(folder, commit, &["src/*.rs"])? {
        if !file.ends_with("tests.rs") {
            let lines = hunks.into_iter().flat_map(|(from, count)| from..from + count).collect();
            all.extend(mistakes(&file, &fs::read_to_string(folder.join(&file))?, &lines));
        }
    }
    let step = all.len().div_ceil(most).max(1);
    Ok(all.into_iter().step_by(step).collect())
}

type Changed = (String, Vec<(usize, usize)>);

pub fn changed(folder: &Path, commit: &str, paths: &[&str]) -> Result<Vec<Changed>> {
    let git = |args: &[&str]| git(folder, args);
    let diff = git(&[&["diff", "-U0", "--no-color", "--no-ext-diff", commit, "--"], paths].concat())?;
    let (mut file, mut changed) = (String::new(), Vec::<Changed>::new());
    for line in diff.lines() {
        if line.starts_with("+++ ") {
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

fn added(hunk: &str) -> Option<(usize, usize)> {
    let place = hunk.split(' ').find_map(|word| word.strip_prefix('+'))?;
    let (from, count) = place.split_once(',').unwrap_or((place, "1"));
    Some((from.parse().ok()?, count.parse().ok()?))
}

// The lines that only tests compile: an item under `#[test]` or `#[cfg(test)]`, wherever it stands.
fn of_tests(lines: &[&str]) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut at = 0;
    while at < lines.len() {
        let attribute = lines[at].trim_start();
        let indent = &lines[at][..lines[at].len() - attribute.len()];
        if !["#[test]", "#[cfg(test)]"].contains(&attribute) && !attribute.starts_with("#[cfg(all(test,") {
            at += 1;
            continue;
        }
        let is_before = |line: &&&str| ["#[", "//"].iter().any(|mark| line.trim_start().starts_with(mark));
        let start = at + lines[at..].iter().take_while(is_before).count();
        let item = lines.get(start).map_or("", |line| line.trim_end());
        let is_module = item.starts_with("mod ") || item.starts_with("pub") && item.contains(" mod ");
        let end = if is_module && item.ends_with('{') {
            // Test modules stand last, and their texts may look like the end of one.
            lines.len()
        } else if item.ends_with([';', ',', '}']) {
            start
        } else {
            let is_end = |line: &&str| {
                let closed = line.strip_prefix(indent).is_some_and(|line| line.starts_with(['}', ']', ')']));
                closed && line.ends_with(['}', ';'])
            };
            lines.iter().skip(start).position(is_end).map_or(lines.len(), |more| start + more)
        };
        found.extend(at..=end);
        at = end + 1;
    }
    found
}

fn mistakes(file: &str, text: &str, lines: &BTreeSet<usize>) -> Vec<Attack> {
    let mut found = Vec::new();
    let all: Vec<&str> = text.lines().collect();
    let tests = of_tests(&all);
    let code = all.iter().enumerate().filter(|(at, _)| !tests.contains(at));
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
                let before = &line[..place];
                if before.matches('"').count() % 2 == 0 && !before.contains("//") {
                    let new = format!("{before}{wrong}{}", &line[place + right.len()..]);
                    add(format!("`{}` for `{}`", wrong.trim(), right.trim()), new);
                }
            }
        }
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
        let folder = crate::tests::folder("mutants");
        fs::create_dir_all(folder.join("src")).unwrap();
        let write = |file: &str, text: &str| fs::write(folder.join("src").join(file), text).unwrap();
        let git = |args: &[&str]| git(&folder, args).unwrap();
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
    fn no_mistake_is_made_in_what_only_tests_compile() {
        let text = "#[test]\n// Why.\nfn one() {\n    a == 1;\n}\nb == 2;\n#[cfg(test)]\nuse a::{\n    b,\n};\nc == 3;\n\
            impl A {\n    #[cfg(test)]\n    fn two(\n        &self,\n    ) -> bool {\n        d == 4\n    }\n    e == 5;\n}\n\
            #[cfg(all(test, unix))]\nfn three() {}\nf == 6;\n#[cfg(test)]\nmod tests {\n    const CODE: &str = \"\n}\n\";\n    g == 7;\n}\n";
        let found = mistakes("a.rs", text, &(1..=40).collect());
        let mut at: Vec<usize> = found.iter().filter_map(|attack| Some(attack.at.as_ref()?.0 + 1)).collect();
        at.dedup();
        assert_eq!(at, [6, 11, 19, 23]);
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
