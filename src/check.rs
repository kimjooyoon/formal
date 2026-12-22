use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{Result, digest, docs, files, setup, ship, write};

const PASSED: &str = "target/passed";

pub fn check(fresh: bool) -> Result<String> {
    setup::installed()?;
    let state = fingerprint()?;
    if !fresh && fs::read_to_string(PASSED).is_ok_and(|passed| passed == state) {
        return Ok("ok".into());
    }
    let models = files(Path::new("spec"), "smt2")?;
    let mut parts: Vec<Box<dyn FnOnce() -> Result<()> + Send>> =
        vec![Box::new(move || prove(fresh)), Box::new(compare)];
    parts.extend(models.iter().map(|path| Box::new(move || ask(path)) as _));
    ship::side_by_side(parts)?;
    write(Path::new(PASSED), state)?;
    Ok("ok".into())
}

fn fingerprint() -> Result<String> {
    let (mut texts, mut tools) = (Vec::new(), Vec::new());
    for extension in ["antt", "json", "smt2", "rt", "rs", "md", "txt"] {
        for path in files(Path::new("."), extension)? {
            texts.push((fs::read(&path)?, path));
        }
    }
    for tool in [std::env::current_exe()?, setup::ANTT.into(), setup::Z3.into()] {
        let tool = fs::metadata(tool)?;
        tools.push((tool.len(), tool.modified()?));
    }
    Ok(digest((texts, tools)))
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

fn z3(model: &str) -> Result<String> {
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

fn compare() -> Result<()> {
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
