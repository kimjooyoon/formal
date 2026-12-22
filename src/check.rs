use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::steady::{Versions, steady};
use crate::{Result, digest, docs, files, setup, ship, write};

const PASSED: &str = "target/passed";
const TRIES: usize = 3;

pub fn check(fresh: bool) -> Result<String> {
    setup::installed()?;
    if !fresh && fs::read_to_string(PASSED).is_ok_and(|passed| versions().is_ok_and(|now| digest(now) == passed)) {
        return Ok("ok".into());
    }
    let work = || {
        let models = files(Path::new("spec"), "smt2")?;
        let mut parts: Vec<Box<dyn FnOnce() -> Result<()> + Send>> =
            vec![Box::new(move || prove(fresh)), Box::new(compare)];
        parts.extend(models.iter().map(|path| Box::new(move || ask(path)) as _));
        ship::side_by_side(parts)
    };
    let (seen, _) = steady(TRIES, versions, work)?;
    write(Path::new(PASSED), digest(seen))?;
    Ok("ok".into())
}

fn versions() -> Result<Versions> {
    let mut versions = Versions::new();
    for extension in ["antt", "json", "smt2", "rt", "rs", "md", "txt"] {
        for path in files(Path::new("."), extension)? {
            versions.insert(path.clone(), digest(fs::read(&path)?));
        }
    }
    for tool in [std::env::current_exe()?, setup::ANTT.into(), setup::Z3.into()] {
        let about = fs::metadata(&tool)?;
        versions.insert(tool.display().to_string(), digest((about.len(), about.modified()?)));
    }
    Ok(versions)
}

fn prove(fresh: bool) -> Result<()> {
    let antt = Command::new(Path::new(setup::ANTT).canonicalize()?)
        .args(["check", docs::SPECS])
        .args(fresh.then_some("--no-cache"))
        .output()?;
    let report = String::from_utf8_lossy(&[antt.stdout, antt.stderr].concat()).into_owned();
    let findings: Vec<&str> =
        report.lines().filter(|l| !l.starts_with("antt: cache:") && !l.contains(" declaration(s) admitted")).collect();
    if antt.status.success() && findings.is_empty() {
        return Ok(());
    }
    Err(format!("{}: {}\n{}", docs::SPECS, antt.status, findings.join("\n")).into())
}

fn query(model: &str) -> Result<(&str, String, String)> {
    let mut full = String::new();
    let (mut status, mut last, mut checked) = (None, None, false);
    let (mut depth, mut start, mut quote) = (0usize, 0, None);
    let mut chars = model.char_indices().peekable();
    while let Some((pos, c)) = chars.next() {
        if let Some(end) = quote {
            if c == end && !(end == '"' && chars.next_if(|(_, v)| *v == '"').is_some()) {
                quote = None;
            }
            continue;
        }
        match c {
            ';' => {
                for (_, b) in chars.by_ref() {
                    if b == '\n' {
                        break;
                    }
                }
            }
            ' ' | '\t' | '\n' | '\r' => {}
            '(' => {
                if depth == 0 {
                    if checked {
                        return Err(format!("byte {pos}: command after check-sat").into());
                    }
                    start = pos;
                }
                depth += 1;
            }
            _ if depth == 0 => return Err(format!("byte {pos}: expected command").into()),
            '"' | '|' => quote = Some(c),
            ')' => {
                depth -= 1;
                if depth != 0 {
                    continue;
                }
                let command = &model[start..=pos];
                let mut words = command[1..command.len() - 1].split_ascii_whitespace();
                let op = words.next().unwrap_or("");
                match op {
                    "set-info" if status.is_none() && words.next() == Some(":status") => {
                        let value = words.next();
                        if !matches!(value, Some("sat" | "unsat")) || words.next().is_some() {
                            return Err(format!("byte {start}: expected sat or unsat").into());
                        }
                        status = value;
                        continue;
                    }
                    "set-logic" | "declare-const" | "declare-fun" | "define-fun" | "declare-sort" | "define-sort" => {}
                    "assert" => last = Some(full.len()..full.len() + command.len() + 1),
                    "check-sat" if words.next().is_none() && last.is_some() => checked = true,
                    _ => return Err(format!("byte {start}: unsupported or misplaced command {op}").into()),
                }
                full.push_str(command);
                full.push('\n');
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(format!("byte {start}: unfinished command").into());
    }
    if !checked {
        return Err(format!("byte {}: missing final check-sat", model.len()).into());
    }
    let mut premises = full.clone();
    premises.replace_range(last.ok_or("missing assertion")?, "");
    Ok((status.ok_or("byte 0: missing :status")?, full, premises))
}

fn ask(path: &str) -> Result<()> {
    let source = fs::read_to_string(path)?;
    let (expected, model, premises) = query(&source).map_err(|e| format!("{path}: {e}"))?;
    let found = z3(&model)?;
    if found != expected {
        return Err(format!("{path}: expected {expected}, got {found}").into());
    }
    let premises = z3(&premises)?;
    if premises != "sat" {
        return Err(format!("{path}: the premises alone are {premises}, so the answer says nothing").into());
    }
    Ok(())
}

#[cfg(test)]
static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn z3(model: &str) -> Result<String> {
    #[cfg(test)]
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut z3 = Command::new(setup::Z3)
        .args(["-smt2", "-in"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("z3: {e}"))?;
    z3.stdin.take().ok_or("z3: no input")?.write_all(model.as_bytes())?;
    let output = z3.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("z3: {}", output.status).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

pub fn compare() -> Result<()> {
    let outputs = docs::outputs()?;
    for (path, text) in &outputs {
        if fs::read_to_string(path).ok().as_ref() != Some(text) {
            return Err(format!("{path} is out of date\nnext: cargo formal gen").into());
        }
    }
    for path in files(Path::new("."), "md")? {
        if !outputs.contains_key(&path) {
            return Err(
                format!("{path} isn't generated\nnext: write it as `@doc` blocks (see src/docs.rs of formal)").into()
            );
        }
    }
    Ok(())
}

#[test]
fn only_the_final_assertion_is_removed() {
    let prefix = r#"(set-info :status unsat) ; (check-sat)
(declare-const |a()| String)
(assert (= |a()| "a)""(; (assert x)"))"#;
    for gap in ["", "\n", "  ", "\n  ", "\t", "\r\n\t", "; (assert false)\n"] {
        for premise in ["true", "false"] {
            let model = format!("{prefix}{gap}(assert {premise}){gap}(assert\n ; )\n false){gap}(check-sat)");
            let (expected, full, base) = query(&model).unwrap();
            assert_eq!(expected, "unsat");
            assert_eq!(base, format!("{}\n(assert {premise})\n(check-sat)\n", prefix.split_once('\n').unwrap().1));
            assert!(full.ends_with("(assert\n ; )\n false)\n(check-sat)\n"));
        }
    }
}

#[test]
fn unsupported_or_ambiguous_models_are_rejected() {
    for commands in [
        "(check-sat)",
        "(assert true)",
        "(assert true)(check-sat)(check-sat)",
        "(assert false)(check-sat)(assert true)",
        "(set-info :status sat)(assert true)(check-sat)",
        "(push 1)(assert true)(check-sat)",
        "(echo \"sat\")(check-sat)",
        ")",
        "(assert \"oops)",
        "(assert |oops)",
    ] {
        let error = query(&format!("(set-info :status sat){commands}")).unwrap_err();
        assert!(error.to_string().contains("byte"), "{commands}: {error}");
    }
    assert!(query("(assert true)(check-sat)").is_err());
}

#[test]
fn contradictory_premises_are_rejected_however_they_are_written() {
    if !Path::new(setup::Z3).exists() {
        return println!("no {}", setup::Z3);
    }
    let folder = crate::tests::folder("premises");
    let path = folder.join("model.smt2").display().to_string();
    let asked = |text: String| {
        fs::write(&path, text).unwrap();
        ask(&path).map_err(|e| e.to_string())
    };
    for gap in ["", "\n", "\n  ", "\n\t", "\r\n", "\r\n\t", "\n; (assert true) (check-sat)\n"] {
        for end in [" ", "\n    ", "\r\n\t"] {
            let model = |premise: &str| {
                format!(
                    "(set-info :status unsat){gap}(declare-const people Int){gap}(assert (and (>= people 0) (< people 5000))){gap}(assert {premise}){gap}(assert{end}(>= (* 2 (+ (* 40 people) (* 50 people))) 900000)){gap}(check-sat)"
                )
            };
            assert_eq!(asked(model("(< people 4000)")), Ok(()), "{gap:?} {end:?}");
            let error = asked(model("(< people 0)")).unwrap_err();
            assert!(error.contains("the premises alone are unsat"), "{gap:?} {end:?}: {error}");
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
#[ignore = "a measurement"]
fn models() {
    use std::sync::atomic::Ordering::Relaxed;
    const ROUNDS: usize = 10;
    let wtn = crate::worktree::main_checkout().unwrap().with_file_name("wtn").join("spec/smt");
    let paths = files(&wtn, "smt2").unwrap();
    assert!(!paths.is_empty());
    for path in &paths {
        let (expected, model, premises) =
            query(&fs::read_to_string(path).unwrap()).map(|q| (q.0.to_string(), q.1, q.2)).unwrap();
        let name = Path::new(path).file_stem().unwrap().display();
        assert_eq!((z3(&model).unwrap(), z3(&premises).unwrap()), (expected.clone(), "sat".into()));
        println!("answered smt.{name} = {expected}, premises sat");
    }
    let before = ASKED.load(Relaxed);
    let mut times: Vec<_> = (0..ROUNDS)
        .map(|_| {
            let start = std::time::Instant::now();
            paths.iter().for_each(|path| ask(path).unwrap());
            start.elapsed().as_micros() / paths.len() as u128
        })
        .collect();
    times.sort_unstable();
    let count = ASKED.load(Relaxed) - before;
    println!("measured smt.z3 {} processes/model", count as f32 / (ROUNDS * paths.len()) as f32);
    println!("measured smt.median {} us/model", (times[ROUNDS / 2 - 1] + times[ROUNDS / 2]) / 2);
}
