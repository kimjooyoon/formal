use super::{CommandLine, Map};
use crate::{Result, measure, ship};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

impl Map {
    pub(crate) fn verify(mut self) -> Result<String> {
        let folders = self.folders.clone();
        let plan = self.pending()?;
        let run = |job: &CommandLine<'_>| execute(&folders[job.repo], job);
        let checks = ship::in_turns(plan.checks.len(), plan.checks.len().min(4), &|i| run(&plan.checks[i]))?;
        let measurements = plan.measurements.iter().flatten().map(run).collect::<Result<Vec<_>>>()?;
        Ok(json!({"files":plan.files,"checks":checks,"measurements":measurements}).to_string())
    }
}

fn execute(folder: &Path, job: &CommandLine<'_>) -> Result<Value> {
    let (program, args) = job.argv.split_first().ok_or("empty check")?;
    let exact = &args[args.len() - job.exact..];
    if exact.iter().any(|name| name.starts_with('-')) {
        return Err("invalid measurement name".into());
    }
    let start = Instant::now();
    let output = Command::new(program).current_dir(folder).args(args).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let failed: Vec<_> = stdout.lines().filter(|line| line.ends_with(" ... FAILED")).take(8).collect();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = &stderr[stderr.ceil_char_boundary(stderr.len().saturating_sub(1024))..];
        return Err(format!("{} {:?} {} {failed:?} {tail}", job.repo, job.argv, output.status).into());
    }
    let mut report = summarize(&stdout, exact).map_err(|e| format!("{}: {e}", job.repo))?;
    report["repo"] = json!(job.repo);
    report["ms"] = json!(start.elapsed().as_millis());
    Ok(report)
}

fn summarize(out: &str, exact: &[&str]) -> Result<Value> {
    let mut passed = 0usize;
    let mut answers = 0usize;
    let mut measured = Vec::new();
    let mut missing = exact.to_vec();
    for line in out.lines() {
        if let Some(summary) = line.strip_prefix("test result: ok. ") {
            passed += summary.split_once(" passed;").ok_or("invalid test summary")?.0.parse::<usize>()?;
        }
        if !exact.is_empty() {
            let payload = match line.strip_prefix("test ").and_then(|s| s.split_once(" ... ")) {
                Some((name, text)) if !text.starts_with("ignored") => {
                    missing.retain(|&test| test != name);
                    text
                }
                _ => line,
            };
            if payload.starts_with("measured ") {
                let metric =
                    measure::metric::<f64>(payload).filter(|m| m.1.is_finite()).ok_or("invalid measurement")?;
                measured.push(metric);
            }
            answers += usize::from(payload.starts_with("answered ") && payload.contains(" = "));
        }
    }
    if !missing.is_empty() || passed < exact.len() {
        return Err(format!("expected {exact:?}, missing {missing:?}, passed {passed}").into());
    }
    if passed == 0 {
        return Err("no tests passed".into());
    }
    let mut report = json!({"passed":passed});
    if !exact.is_empty() {
        report["exact"] = json!(exact);
        report["measured"] = json!(measured);
        report["answers"] = json!(answers);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_tests_must_run_even_when_cargo_succeeds() {
        let zero = "test result: ok. 0 passed; 0 failed";
        let one = "test a ... measured latency 12 ms\nok\ntest result: ok. 1 passed; 0 failed";
        assert!(summarize(zero, &["a"]).is_err());
        assert!(summarize(one, &["ab"]).is_err());
        assert!(summarize(one, &["a", "b"]).is_err());
        assert!(summarize("test a ... ignored\ntest result: ok. 0 passed; 0 failed", &["a"]).is_err());
        assert!(summarize("test a ... ignored\ntest result: ok. 1 passed; 1 ignored", &["a"]).is_err());
        assert!(summarize("test a ... measured time NaN ms\ntest result: ok. 1 passed; 0 failed", &["a"]).is_err());
        let both = format!(
            "{zero}\n{one}\ntest b ... answered q = answered measured time 10 ms\nok\ntest result: ok. 1 passed; 0 failed"
        );
        assert_eq!(
            summarize(&both, &["a", "b"]).unwrap(),
            json!({"passed":2,"exact":["a","b"],"answers":1,"measured":[["latency",12.0,"ms"]]})
        );
        assert_eq!(summarize(&both, &[]).unwrap(), json!({"passed":2}));
    }
}

#[test]
fn workspace_verification_runs_locked_checks_before_measurements() {
    use crate::{git, write};
    let folder = crate::tests::folder("verify");
    git(&folder, &["init", "-q"]).unwrap();
    let workspace = || {
        let mut map = Map::default();
        map.folders.insert("fixture".into(), folder.clone());
        map.add(super::Node {
            repo: "fixture".into(),
            file: "src/lib.rs".into(),
            lines: 1..=1,
            name: "rate".into(),
            about: String::new(),
            text: format!("#[test]\n{}\nfn rate() {{}}", measure::MARK),
            kind: super::Kind::Test,
        });
        map.users.push(Default::default());
        map
    };
    let clean = workspace().verify().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&clean).unwrap(), json!({"checks":[],"files":[],"measurements":[]}));
    write(&folder.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n[workspace]\n")
        .unwrap();
    let source = folder.join("src/lib.rs");
    let run = |body: &str| {
        write(
            &source,
            format!(
                "#[test]\nfn gate(){{{body}}}\n#[test]\n{}\nfn rate(){{std::fs::write(\"ran\", b\"\").unwrap();println!(\"measured time 0.2 ms\");}}",
                measure::MARK
            ),
        )
        .unwrap();
        workspace().verify()
    };
    write(&source, "").unwrap();
    crate::output(Command::new("cargo").current_dir(&folder).args(["generate-lockfile", "--offline"])).unwrap();
    assert!(run("panic!()").unwrap_err().to_string().contains("gate"));
    assert!(!folder.join("ran").exists());
    let result: Value = serde_json::from_str(&run("").unwrap()).unwrap();
    assert!(folder.join("ran").is_file());
    assert_eq!(result["checks"][0]["passed"], 1);
    assert_eq!(result["measurements"][0]["exact"], json!(["rate"]));
    assert_eq!(result["measurements"][0]["measured"], json!([["time", 0.2, "ms"]]));
    std::fs::remove_dir_all(folder).unwrap();
}
