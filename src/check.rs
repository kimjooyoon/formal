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

fn ask(path: &str) -> Result<()> {
    let model = fs::read_to_string(path)?;
    let expected = model
        .lines()
        .find_map(|line| line.strip_prefix("(set-info :status ")?.strip_suffix(')'))
        .ok_or(format!("{path}: no :status"))?
        .to_string();
    if model.matches("(check-sat)").count() != 1 || model.contains("(echo ") {
        return Err(format!("{path}: has to ask (check-sat), once, and print nothing else").into());
    }
    let model = model.replace(&format!("(set-info :status {expected})"), "");
    let found = z3(&model)?;
    if found != expected {
        return Err(format!("{path}: expected {expected}, got {found}").into());
    }
    let (premises, _) = model.rsplit_once("\n(assert ").ok_or(format!("{path}: no assertion"))?;
    let premises = z3(&format!("{premises}\n(check-sat)"))?;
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
    Ok(String::from_utf8(z3.wait_with_output()?.stdout)?.trim().to_string())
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
