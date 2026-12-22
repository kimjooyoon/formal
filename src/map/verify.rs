use super::{CommandLine, Map};
use crate::{Result, digest, git, measure, ship};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

pub(super) const TESTS: [&str; 5] = ["cargo", "test", "--locked", "--workspace", "--all-targets"];

impl Map {
    pub(crate) fn verify_all(mut self, extra: &[&str]) -> Result<String> {
        let parent = Path::new("..").canonicalize()?;
        for &name in extra {
            let folder = parent.join(name).canonicalize()?;
            if folder.parent() != Some(&parent)
                || super::called(&folder) != name
                || !folder.join(".git").is_dir()
                || !folder.join("Cargo.toml").is_file()
            {
                return Err(format!("expected a sibling Cargo repository: {name}").into());
            }
            self.folders.insert(name.to_string(), folder);
        }
        let repos: Vec<_> = self.folders.keys().collect();
        let mut args = TESTS.to_vec();
        args.extend(["--", "--format", "pretty", "--color", "never"]);
        let checked = ship::in_turns(repos.len(), repos.len().min(4), &|i| {
            let repo = repos[i];
            let job = CommandLine { repo, argv: args.to_vec(), exact: 0 };
            let mut names = Vec::new();
            let report = execute(&self.folders[repo], &job, Some(&mut names))?;
            Ok((report, names))
        })?;
        let mut measurements = Vec::new();
        let mut checks = Vec::new();
        for (repo, (report, names)) in repos.into_iter().zip(checked) {
            checks.push(report);
            if !names.is_empty() {
                let mut argv = args.to_vec();
                argv.extend(["--ignored", "--exact", "--nocapture", "--test-threads=1"]);
                argv.extend(names.iter().map(String::as_str));
                measurements.push(execute(&self.folders[repo], &CommandLine { repo, argv, exact: names.len() }, None)?);
            }
        }
        Ok(json!({"scope":"all","checks":checks,"measurements":measurements}).to_string())
    }

    pub(crate) fn verify(mut self) -> Result<String> {
        let folders = self.folders.clone();
        let plan = self.pending()?;
        let full = plan.unindexed.as_ref().is_some_and(|files| !files.is_empty());
        let jobs = plan.measurements.as_deref().unwrap_or_default();
        let checks = ship::in_turns(plan.checks.len(), plan.checks.len().min(4), &|i| {
            let check = &plan.checks[i];
            let mut found = Vec::new();
            let report = execute(&folders[check.repo], check, full.then_some(&mut found))?;
            if full {
                let expected =
                    jobs.iter().find(|j| j.repo == check.repo).map_or(&[][..], |j| &j.argv[j.argv.len() - j.exact..]);
                if found != expected {
                    return Err(format!("{}: measurement mismatch, planned {expected:?}, discovered {found:?}. Run cargo formal verify --all",check.repo).into());
                }
            }
            Ok(report)
        })?;
        let measurements = jobs.iter().map(|job| execute(&folders[job.repo], job, None)).collect::<Result<Vec<_>>>()?;
        Ok(json!({"files":plan.files,"checks":checks,"measurements":measurements}).to_string())
    }
}

fn execute(folder: &Path, job: &CommandLine<'_>, discover: Option<&mut Vec<String>>) -> Result<Value> {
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
    if let Some(names) = discover {
        let (found, count) = measurement_names(&stdout).map_err(|e| format!("{}: {e}", job.repo))?;
        *names = found;
        report["ignored"] = json!(count);
    }
    if job.exact > 0 {
        let commit = git(folder, &["describe", "--always", "--dirty", "--abbrev=40", "--exclude", "*"]);
        report["commit"] = json!(commit.ok());
        report["lock"] = json!(digest(std::fs::read(folder.join("Cargo.lock"))?));
        report["argv"] = json!(job.argv);
    }
    report["repo"] = json!(job.repo);
    report["ms"] = json!(start.elapsed().as_millis());
    Ok(report)
}

fn measurement_names(out: &str) -> Result<(Vec<String>, usize)> {
    let mut count = 0;
    let mut ignored = std::collections::BTreeMap::new();
    for line in out.lines() {
        let Some((name, reason)) = line.strip_prefix("test ").and_then(|s| s.split_once(" ... ignored")) else {
            continue;
        };
        count += 1;
        let marked = reason == ", a measurement";
        if let Some(previous) = ignored.insert(name, marked)
            && (previous || marked)
        {
            return Err(format!("ambiguous measurement: {name}").into());
        }
    }
    Ok((ignored.into_iter().filter(|(_, marked)| *marked).map(|(name, _)| name.into()).collect(), count))
}

fn summarize(out: &str, exact: &[&str]) -> Result<Value> {
    let mut passed = 0usize;
    let mut answers = 0usize;
    let mut measured = Vec::new();
    let mut missing = exact.to_vec();
    let mut under = None;
    for line in out.lines() {
        if let Some(summary) = line.strip_prefix("test result: ok. ") {
            passed += summary.split_once(" passed;").ok_or("invalid test summary")?.0.parse::<usize>()?;
        }
        if !exact.is_empty() {
            let (test, payload) = measure::payload(line);
            if let Some(name) = test {
                missing.retain(|&test| test != name);
                under = None;
            }
            under = measure::conditions(payload).or(under);
            if payload.starts_with("measured ") {
                let metric =
                    measure::metric::<f64>(payload).filter(|m| m.1.is_finite()).ok_or("invalid measurement")?;
                let mut metric = json!(metric);
                if let (Some(under), Some(metric)) = (&under, metric.as_array_mut()) {
                    metric.push(json!(under));
                }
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
    fn only_explicit_unambiguous_measurements_run() {
        let line = "test module::rate ... ignored, a measurement";
        let other = "test module::rate ... ignored, requires a device";
        for output in [format!("{line}\n{line}"), format!("{line}\n{other}"), format!("{other}\n{line}")] {
            assert!(measurement_names(&output).is_err());
        }
        let report =
            format!("{line}\ntest skip ... ignored\ntest other ... ignored, a measurement extra\ntest b ... ok");
        assert_eq!(measurement_names(&report).unwrap(), (vec!["module::rate".to_string()], 3));
    }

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
        let under = "test a ... under mode=shared processes=1\nmeasured rss 3 KiB/group\nok\ntest b ... measured time 1 ms\nok\ntest result: ok. 2 passed; 0 failed";
        assert_eq!(
            summarize(under, &["a", "b"]).unwrap()["measured"],
            json!([["rss", 3.0, "KiB/group", {"mode":"shared","processes":"1"}], ["time", 1.0, "ms"]])
        );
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
    write(&folder.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n[workspace]\nmembers=['member']\ndefault-members=['.']\n")
        .unwrap();
    write(&folder.join("member/Cargo.toml"), "[package]\nname='member'\nversion='0.1.0'\nedition='2024'\n").unwrap();
    let member = folder.join("member/src/lib.rs");
    write(&member, "#[test]\nfn member_gate(){panic!()}").unwrap();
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
    assert!(run("").unwrap_err().to_string().contains("member_gate"));
    assert!(!folder.join("ran").exists());
    write(&member, "#[test]\nfn member_gate(){}").unwrap();
    assert!(run("panic!()").unwrap_err().to_string().contains("gate"));
    assert!(workspace().verify_all(&[]).unwrap_err().to_string().contains("gate"));
    assert!(!folder.join("ran").exists());
    let mut incomplete = workspace();
    incomplete.nodes.clear();
    incomplete.users.clear();
    write(
        &source,
        format!(
            "#[test]\nfn gate(){{}}\n#[test]\n{}\nfn rate(){{std::fs::write(\"ran\", b\"\").unwrap();}}",
            measure::MARK
        ),
    )
    .unwrap();
    assert!(incomplete.verify().unwrap_err().to_string().contains("measurement mismatch"));
    assert!(!folder.join("ran").exists());
    let result: Value = serde_json::from_str(&run("").unwrap()).unwrap();
    assert!(folder.join("ran").is_file());
    assert_eq!(result["checks"][0]["passed"], 2);
    assert_eq!(result["measurements"][0]["exact"], json!(["rate"]));
    assert_eq!(result["measurements"][0]["measured"], json!([["time", 0.2, "ms"]]));
    let lock = digest(std::fs::read(folder.join("Cargo.lock")).unwrap());
    assert_eq!(result["measurements"][0]["lock"], json!(lock));
    assert!(result["measurements"][0]["argv"].as_array().unwrap().contains(&json!("rate")));
    std::fs::remove_file(folder.join("ran")).unwrap();
    git(&folder, &["add", "Cargo.toml"]).unwrap();
    git(&folder, &["-c", "user.name=a", "-c", "user.email=a@localhost", "commit", "-q", "-m", "a"]).unwrap();
    let all: Value = serde_json::from_str(&workspace().verify_all(&[]).unwrap()).unwrap();
    assert_eq!(all["scope"], "all");
    assert_eq!(all["checks"][0]["passed"], 2);
    assert_eq!(all["checks"][0]["ignored"], 1);
    assert_eq!(all["measurements"][0]["exact"], json!(["rate"]));
    assert_eq!(all["measurements"][0]["commit"], json!(git(&folder, &["rev-parse", "HEAD"]).unwrap()));
    assert!(folder.join("ran").is_file());
    assert!(workspace().verify_all(&[".."]).is_err());
    std::fs::remove_dir_all(folder).unwrap();
}
