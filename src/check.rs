//! `check`: do the specifications hold, and do the generated files follow from them?

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use crate::{Result, docs, files, setup};

/// Holds the fingerprint of the last state that passed.
const PASSED: &str = "target/passed";

/// Unless `fresh`, a state that has passed on this machine passes again unread, and AnTT uses its cache.
pub fn check(fresh: bool) -> Result<()> {
    setup::installed()?;
    let state = fingerprint()?;
    if !fresh && fs::read_to_string(PASSED).is_ok_and(|passed| passed == state) {
        println!("ok: nothing changed since the last check");
        return Ok(());
    }
    let models = files(Path::new("spec"), "smt2")?;
    let problems = thread::scope(|scope| {
        let mut parts = vec![scope.spawn(|| text(prove(fresh))), scope.spawn(|| text(compare()))];
        parts.extend(models.iter().map(|path| scope.spawn(move || text(ask(path)))));
        parts.into_iter().map(|part| part.join().expect("no panic")).collect::<Vec<_>>()
    });
    let problems: Vec<String> = problems.into_iter().filter_map(|problem| problem.err()).collect();
    if !problems.is_empty() {
        return Err(problems.join("\nerror: ").into());
    }
    fs::create_dir_all("target")?;
    fs::write(PASSED, state)?;
    println!("ok: specs proved, {} Z3 models, generated files fit", models.len());
    Ok(())
}

/// Errors as text, which can pass between threads.
fn text(result: Result<()>) -> std::result::Result<(), String> {
    result.map_err(|error| error.to_string())
}

/// A hash of every file that a verdict depends on, and of the tools that give it.
fn fingerprint() -> Result<String> {
    let mut hasher = DefaultHasher::new();
    for extension in ["antt", "json", "smt2", "rt", "rs", "md", "txt"] {
        for path in files(Path::new("."), extension)? {
            fs::read(&path)?.hash(&mut hasher);
            path.hash(&mut hasher);
        }
    }
    for tool in [std::env::current_exe()?, setup::ANTT.into(), setup::Z3.into()] {
        let tool = fs::metadata(tool)?;
        (tool.len(), tool.modified()?).hash(&mut hasher);
    }
    Ok(format!("{:016x}", hasher.finish()))
}

/// The theorems. AnTT prints warnings also when it accepts. They count as
/// problems here, so that a passing check prints nothing to read.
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

/// One Z3 model. Its last assertion is the question and the others are premises.
/// An `unsat` says something only if the premises alone can be met.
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
    // (Z3 isn't told the expected answer)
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

/// What Z3 answers.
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

/// The generated files, and that there are no other documents.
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
