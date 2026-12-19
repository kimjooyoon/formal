//! Many mistakes in one build: every function that gets some has its body once for each of them and once as it is, and
//! a setting of the process says which runs. So `weaken` compiles once, and tries the mistakes side by side.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::thread;

use crate::Result;
use crate::attack::Attack;
use crate::map::Map;

/// The setting with the number of the mistake that is on.
pub const SWITCH: &str = "FORMAL_MISTAKE";

/// How many run side by side. (Most tests use several threads themselves.)
const RUNNING: usize = 4;

/// How often mistakes that don't compile are taken out.
const TRIES: usize = 6;

/// The first file of the library gets this.
const ASKED: &str = "
#[doc(hidden)]
pub fn formal_mistake(number: usize) -> bool {
    static ON: std::sync::LazyLock<Option<usize>> =
        std::sync::LazyLock::new(|| std::env::var(\"FORMAL_MISTAKE\").ok()?.parse().ok());
    *ON == Some(number)
}
";
const ROOT: &str = "src/lib.rs";

/// A run of the tests: whether all passed, and else which didn't.
type Outcome = (bool, String);

/// What the tests say of the mistakes that can be in one build. What isn't in the result has to be tried alone.
pub fn together(
    attacks: &[Attack],
    map: &Map,
    folder: &Path,
    put: &dyn Fn(&str, &[u8]) -> Result<()>,
    errors: &dyn Fn() -> Result<BTreeSet<(String, usize)>>,
    test: &(dyn Fn(usize) -> std::result::Result<Outcome, String> + Sync),
) -> Result<BTreeMap<usize, Outcome>> {
    let mut texts = BTreeMap::from([(ROOT.to_string(), String::new())]);
    for file in attacks.iter().map(|attack| &attack.file).chain([&ROOT.to_string()]) {
        match fs::read_to_string(folder.join(file)) {
            Ok(text) => _ = texts.insert(file.clone(), text),
            Err(_) => return Ok(BTreeMap::new()),
        }
    }
    // For each file and function, the mistakes in it.
    let mut places: BTreeMap<(&str, usize, usize), Vec<usize>> = BTreeMap::new();
    for (number, attack) in attacks.iter().enumerate() {
        let Some((at, _)) = &attack.at else { continue };
        let lines: Vec<&str> = texts[&attack.file].lines().collect();
        let around = map
            .around(&attack.file, at + 1)
            .and_then(|(around, _)| body(&lines, around.start() - 1..*around.end(), *at));
        if let Some(body) = around.filter(|body| body.contains(at)) {
            places.entry((&attack.file, body.start, body.end)).or_default().push(number);
        }
    }
    let mut is_built = false;
    for _ in 0..TRIES {
        places.retain(|_, numbers| !numbers.is_empty());
        if places.is_empty() {
            break;
        }
        let mut made = BTreeMap::new();
        for (file, text) in &texts {
            let here = places.iter().filter(|((of, ..), _)| of == file);
            let (new, whose) = switched(text, here.map(|((_, start, end), numbers)| (*start..*end, numbers)), attacks);
            put(file, (new + if file == ROOT { ASKED } else { "" }).as_bytes())?;
            made.insert(file.clone(), whose);
        }
        let wrong = errors()?;
        if wrong.is_empty() {
            is_built = true;
            break;
        }
        // (an error outside of them is about having two bodies, so that function has none)
        let mut out: BTreeSet<usize> = BTreeSet::new();
        for (file, line) in &wrong {
            let hit = made.get(file).and_then(|whose| whose.iter().find(|(lines, _)| lines.contains(line)));
            out.extend(hit.into_iter().flat_map(|(_, numbers)| numbers));
        }
        if out.is_empty() {
            break;
        }
        places.values_mut().for_each(|numbers| numbers.retain(|number| !out.contains(number)));
    }
    let all: Vec<usize> = places.into_values().flatten().collect();
    let done = Mutex::new(BTreeMap::new());
    // (if it fails with all switched off, it says nothing)
    if is_built && test(0)?.0 {
        let left = Mutex::new(all);
        let work = || -> std::result::Result<(), String> {
            while let Some(number) = { left.lock().expect("no panic").pop() } {
                let outcome = test(number + 1)?;
                done.lock().expect("no panic").insert(number, outcome);
            }
            Ok(())
        };
        thread::scope(|scope| {
            let running: Vec<_> = (0..RUNNING).map(|_| scope.spawn(work)).collect();
            running.into_iter().try_for_each(|running| running.join().expect("no panic"))
        })?;
    }
    for (file, text) in &texts {
        put(file, text.as_bytes())?;
    }
    Ok(done.into_inner()?)
}

/// The lines between the braces of a function, as rustfmt writes it, or of a closure in it if two bodies would give two
/// types. Not for `const`, which can't ask for a setting.
fn body(lines: &[&str], around: Range<usize>, at: usize) -> Option<Range<usize>> {
    let around = around.start..around.end.min(lines.len());
    let is_start = |line: &str| {
        let words: Vec<&str> = line.split_whitespace().take_while(|word| *word != "fn").collect();
        line.contains("fn ") && words.iter().all(|word| word.starts_with("pub"))
    };
    let first = around.clone().find(|at| is_start(lines[*at]))?;
    let start = (first..around.end).find(|at| lines[*at].ends_with('{'))? + 1;
    if lines[first..start].iter().any(|line| line.contains("-> impl ")) {
        let start = (start..at).find(|start| {
            let end = format!("{}}}", &lines[*start][..lines[*start].len() - lines[*start].trim_start().len()]);
            lines[*start].ends_with("| {") && !lines[*start..at].iter().any(|line| line.starts_with(&end))
        })?;
        let indent = lines[start].len() - lines[start].trim_start().len();
        let end = (at..around.end).find(|end| lines[*end].find('}') == Some(indent))?;
        return Some(start + 1..end);
    }
    (lines[around.end - 1].trim() == "}" && start < around.end - 1).then_some(start..around.end - 1)
}

/// The file with all bodies, and which lines of it (from 1 on) belong to which mistakes.
#[allow(clippy::type_complexity)]
fn switched<'a>(
    text: &str,
    places: impl Iterator<Item = (Range<usize>, &'a Vec<usize>)>,
    attacks: &[Attack],
) -> (String, Vec<(Range<usize>, Vec<usize>)>) {
    let lines: Vec<&str> = text.lines().collect();
    let (mut new, mut whose, mut next) = (Vec::<&str>::new(), Vec::new(), 0);
    let mut heads = Vec::new();
    let places: Vec<_> = places.collect();
    for (_, numbers) in &places {
        heads.extend(numbers.iter().map(|number| format!("if crate::formal_mistake({}) {{", number + 1)));
    }
    let mut heads = heads.iter();
    for (body, numbers) in places {
        new.extend(&lines[next..body.start]);
        let whole = new.len();
        for number in numbers {
            let start = new.len();
            new.push(heads.next().expect("one for each"));
            let (at, wrong) = attacks[*number].at.as_ref().expect("only those have a place");
            new.extend(body.clone().map(|line| if line == *at { wrong.as_str() } else { lines[line] }));
            new.push("} else");
            whose.push((start + 1..new.len() + 1, vec![*number]));
        }
        new.push("{");
        new.extend(&lines[body.clone()]);
        new.push("}");
        // (found only if none of those above has the line)
        whose.push((whole..new.len() + 2, numbers.clone()));
        next = body.end;
    }
    new.extend(&lines[next..]);
    (new.join("\n") + "\n", whose)
}

/// The places of the errors if the tests in this folder don't compile.
pub fn errors(folder: &Path, near: &[String]) -> Result<BTreeSet<(String, usize)>> {
    let mut command = Command::new("cargo");
    command.args(["test", "--no-run", "--message-format", "short", "--config", "profile.dev.debug=false"]);
    near.iter().for_each(|near| _ = command.args(["--config", near]));
    let done = command.current_dir(folder).output()?;
    if done.status.success() {
        return Ok(BTreeSet::new());
    }
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    let mut places: BTreeSet<(String, usize)> = said
        .lines()
        .filter(|line| line.contains(": error"))
        .filter_map(|line| {
            let mut parts = line.split(':');
            Some((parts.next()?.to_string(), parts.next()?.parse().ok()?))
        })
        .collect();
    if places.is_empty() {
        places.insert((said, 0));
    }
    Ok(places)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "fn more(a: u32) -> u32 {
    a + 1
}

fn all() -> impl Iterator<Item = u32> {
    (0..3).map(|at| {
        at + 2
    })
}

const fn fixed() -> u32 {
    1 + 1
}
";

    #[test]
    fn each_mistake_has_a_body_of_its_own() {
        let lines: Vec<&str> = CODE.lines().collect();
        assert_eq!(body(&lines, 0..3, 1), Some(1..2));
        assert_eq!(body(&lines, 4..9, 6), Some(6..7), "two closures would be two types");
        assert_eq!(body(&lines, 10..13, 11), None, "a constant can't ask");
        let wrong = |at, new: &str| Attack { at: Some((at, new.into())), ..Attack::default() };
        let attacks = [wrong(1, "    a - 1"), wrong(6, "        at - 2")];
        let (new, whose) = switched(CODE, [(1..2, &vec![0]), (6..7, &vec![1])].into_iter(), &attacks);
        let start = "fn more(a: u32) -> u32 {\nif crate::formal_mistake(1) {\n    a - 1\n} else\n{\n    a + 1\n}\n}\n";
        assert!(new.starts_with(start), "{new}");
        let of = |line: &str| {
            let at = new.lines().position(|other| other == line).unwrap() + 1;
            whose.iter().find(|(lines, _)| lines.contains(&at)).map(|(_, numbers)| numbers.clone())
        };
        assert_eq!((of("    a - 1"), of("        at - 2")), (Some(vec![0]), Some(vec![1])));
        assert_eq!(of("    1 + 1"), None);
    }

    /// One mistake compiles, one doesn't, and one is where nothing can be switched.
    #[test]
    fn what_cant_be_switched_is_left_for_later() {
        let (around, map) = crate::map::tests::example("switch");
        let folder = around.join("upper");
        let wrong = |at, new: &str| Attack { file: ROOT.into(), at: Some((at, new.into())), ..Attack::default() };
        let attacks = [wrong(4, "        wrong"), wrong(9, "    String::new()"), wrong(0, "struct Shop();")];
        let built = std::cell::RefCell::new(Vec::new());
        let put = |_: &str, text: &[u8]| {
            built.borrow_mut().push(String::from_utf8(text.to_vec())?);
            Ok(())
        };
        let errors = || {
            let text = built.borrow().last().cloned().unwrap_or_default();
            let wrong = text.lines().position(|line| line.trim() == "wrong");
            Ok(wrong.into_iter().map(|at| (ROOT.to_string(), at + 1)).collect())
        };
        let test = |mistake: usize| Ok((mistake == 0, format!("{mistake}")));
        let done = together(&attacks, &map, &folder, &put, &errors, &test).unwrap();
        assert_eq!(done, BTreeMap::from([(1, (false, "2".to_string()))]));
        let before = fs::read_to_string(folder.join(ROOT)).unwrap();
        assert_eq!((built.borrow().len(), built.borrow().last()), (3, Some(&before)), "twice built, and put back");
        // If the tests fail with all switched off, nothing is known.
        let test = |_: usize| Ok((false, String::new()));
        assert!(together(&attacks, &map, &folder, &put, &errors, &test).unwrap().is_empty());
        fs::remove_dir_all(around).unwrap();
    }
}
