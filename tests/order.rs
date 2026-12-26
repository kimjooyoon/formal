use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;
use std::{env, fs};

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn said(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(output.status.success(), "{command:?}: {text}{}", String::from_utf8_lossy(&output.stderr));
    text
}

fn is_test(line: &str) -> bool {
    line.starts_with("test ") && [" ... ok", " ... FAILED"].iter().any(|end| line.ends_with(end))
}

// What was run for one mistake: the tests up to the first that failed, and the time until then.
#[derive(Default)]
struct Run {
    tests: usize,
    binaries: usize,
    ms: u128,
    is_noticed: bool,
}

impl Place {
    fn new(name: &str) -> Place {
        let root = env::temp_dir().join(format!("formal-order-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let place = Place(root.canonicalize().unwrap());
        let (calls, real) = (place.0.join("calls"), said(Command::new("sh").args(["-c", "command -v cargo"])));
        place.program("cargo", &format!("echo >> '{}'\nexec '{real}' \"$@\"", calls.display()));
        place
    }

    fn program(&self, name: &str, text: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        said(Command::new("chmod").arg("755").arg(path));
    }

    fn here(&self) -> PathBuf {
        self.0.join("here")
    }

    fn git(&self, args: &[&str]) {
        let git = ["-c", "user.name=test", "-c", "user.email=test@localhost"];
        said(Command::new("git").current_dir(self.here()).args(git).args(args));
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.here().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-q", "-m", "a change"]);
    }

    fn weaken(&self, args: &[&str]) -> serde_json::Value {
        let path = format!("{}:{}", self.0.join("bin").display(), env::var("PATH").unwrap());
        let mut call = Command::new(env!("CARGO_BIN_EXE_formal"));
        call.current_dir(self.here()).env("PATH", path).env("XDG_CACHE_HOME", self.0.join("cache"));
        let done = call.env_remove("FORMAL_ROOT").arg("weaken").args(args).output().unwrap();
        serde_json::from_slice(&done.stdout).unwrap()
    }

    fn calls(&self) -> usize {
        let calls = fs::read_to_string(self.0.join("calls")).unwrap_or_default().lines().count();
        _ = fs::remove_file(self.0.join("calls"));
        calls
    }

    fn runs(&self) -> BTreeMap<usize, Run> {
        let mut runs = BTreeMap::<usize, Run>::new();
        let mut files: Vec<PathBuf> = fs::read_dir(self.here().join("target/weaken/target"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort_by_key(|file| !file.display().to_string().ends_with("-first"));
        for file in files {
            let Some(name) = file.file_name().unwrap().to_str().unwrap().strip_prefix("said-") else { continue };
            let run = runs.entry(name.trim_end_matches("-first").parse().unwrap()).or_default();
            let (text, about) = (fs::read_to_string(&file).unwrap(), fs::metadata(&file).unwrap());
            let tests: Vec<&str> = text.lines().filter(|line| is_test(line)).collect();
            let failed = tests.iter().position(|line| line.ends_with("FAILED"));
            run.tests += failed.map_or(tests.len(), |at| at + 1);
            run.is_noticed |= failed.is_some();
            run.binaries += text.matches("     Running ").count();
            run.ms +=
                about.modified().unwrap().duration_since(about.created().unwrap()).unwrap_or_default().as_millis();
        }
        runs
    }

    fn kept(&self) -> PathBuf {
        self.here().join("target/weaken-order")
    }
}

const FUNCTIONS: usize = 6;
// The calibration sees mistakes in the first ones alone.
const KNOWN: usize = 4;
const UNSEEN: usize = 5;
const SLOWER: &str = "        std::thread::sleep(std::time::Duration::from_millis(100));\n";

// Tests `y_N` and `z_N` see the same of `f_N`, `z_N` sooner; the 60 others see nothing and come before them.
fn package(place: &Place, wait: u32) {
    place.write("Cargo.toml", "[package]\nname = \"here\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n");
    place.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"here\"\nversion = \"0.1.0\"\n");
    place.write(".gitignore", "target\n");
    let mut code = String::new();
    let mut tests = String::from("\n#[cfg(test)]\nmod tests {\n    use super::*;\n");
    let mut test = |name: String, lines: &str| tests += &format!("\n    #[test]\n    fn {name}() {{\n{lines}    }}\n");
    let wait = &format!("        std::thread::sleep(std::time::Duration::from_millis({wait}));\n");
    (0..60).for_each(|n| test(format!("a_{n}"), wait));
    for n in 0..FUNCTIONS {
        code += &format!("{}{}}}\n\n", start(n), body("c"));
        let least = if n == UNSEEN { 3 } else { 2 };
        let line = format!("        assert!(!f_{n}({least}, 2));\n");
        // Far more than a line can be read too late on a busy machine.
        test(format!("y_{n}"), &format!("{SLOWER}{wait}{line}"));
        test(format!("z_{n}"), &line);
    }
    place.write("src/lib.rs", &(code + &tests + "}\n"));
}

fn start(n: usize) -> String {
    format!("pub fn f_{n}(a: u32, b: u32) -> bool {{\n")
}

fn body(name: &str) -> String {
    format!("    let {name} = a;\n    {name} < b\n")
}

fn edit(place: &Place, functions: usize, from: &str, to: &str) {
    let mut code = fs::read_to_string(place.here().join("src/lib.rs")).unwrap();
    for n in 0..functions {
        code = code.replace(&(start(n) + &body(from)), &(start(n) + &body(to)));
    }
    place.write("src/lib.rs", &code);
    place.commit();
}

// Commits: the package, then changed code to calibrate with, then other code to judge the order by.
fn example(place: &Place, wait: u32) -> u128 {
    package(place, wait);
    said(Command::new("git").args(["init", "-q", "-b", "main"]).arg(place.here()));
    place.git(&["remote", "add", "origin", "https://github.com/owner/here"]);
    place.commit();
    edit(place, KNOWN, "c", "d");
    let start = Instant::now();
    let calibrated = place.weaken(&["calibrate", "HEAD~1"]);
    let count = |name: &str| calibrated[name].as_u64().unwrap() as usize;
    assert_eq!((count("first"), count("tests"), count("mistakes")), (KNOWN, 60 + 2 * FUNCTIONS, KNOWN));
    let calibration = start.elapsed().as_millis();
    edit(place, KNOWN, "d", "e");
    edit(place, FUNCTIONS, "c", "e");
    calibration
}

#[test]
fn what_the_first_tests_miss_all_tests_judge() {
    let place = Place::new("judge");
    // Without a map each mistake is built alone, which takes less time for so few.
    place.program("rust-analyzer", "exit 1");
    example(&place, 10);
    let kept = fs::read_to_string(place.kept()).unwrap();
    let order: serde_json::Value = serde_json::from_str(&kept).unwrap();
    let ms = |kind: &str, n: usize| order["seen"][format!("tests::{kind}_{n}")][0].as_i64().unwrap();
    println!("margin {}", (0..KNOWN).map(|n| ms("y", n) - ms("z", n)).min().unwrap());
    let first: Vec<&str> = order["first"].as_array().unwrap().iter().map(|test| test.as_str().unwrap()).collect();
    assert!(!first.is_empty() && first.iter().all(|test| test.contains("::z_")), "{first:?}");
    let vectors = order["seen"].as_object().unwrap();
    assert_eq!(vectors.len(), 60 + 2 * FUNCTIONS);
    let tried = order["mistakes"].as_array().unwrap().len();
    assert!(vectors.values().all(|seen| seen[1].as_str().unwrap().len() == tried));

    let is_ordered = || place.here().join("target/weaken/target/said-0-first").exists();
    let missed = place.weaken(&["since", "HEAD~2"]);
    assert!(is_ordered() && missed["error"] == "not_noticed" && missed["tried"] == 6, "{missed}");
    assert_eq!(missed["missed"].as_array().unwrap().len(), 1, "{missed}");
    let runs = place.runs();
    let is_whole = |mistake: usize| place.here().join(format!("target/weaken/target/said-{mistake}")).exists();
    assert_eq!((0..=FUNCTIONS).filter(|mistake| is_whole(*mistake)).count(), 1 + FUNCTIONS - KNOWN);
    assert_eq!(runs.values().filter(|run| run.is_noticed).count(), FUNCTIONS - 1, "also what the first ones missed");

    fs::remove_file(place.kept()).unwrap();
    assert_eq!((place.weaken(&["since", "HEAD~2"]), is_ordered()), (missed, false), "nothing is known");
}

fn percentile<T: Copy + Ord>(values: &mut [T], part: usize) -> T {
    values.sort_unstable();
    values[(values.len() * part).div_ceil(100).max(1) - 1]
}

fn compare(name: &str, place: &Place, since: &str, rounds: usize, calibration: u128) {
    let kept = fs::read(place.kept()).unwrap();
    let mut verdicts = Vec::new();
    for build in ["cold", "warm"] {
        let mut all = [const { (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()) }; 2];
        for round in 0..rounds {
            for at in [round % 2, 1 - round % 2] {
                if build == "cold" {
                    _ = fs::remove_dir_all(place.here().join("target/weaken"));
                }
                _ = fs::remove_file(place.kept());
                if at == 1 {
                    fs::write(place.kept(), &kept).unwrap();
                }
                place.calls();
                let start = Instant::now();
                verdicts.push(place.weaken(&["since", since]));
                let (whole, tests, times, calls, binaries) = &mut all[at];
                whole.push(start.elapsed().as_millis());
                calls.push(place.calls());
                let runs = place.runs();
                binaries.push(runs.values().map(|run| run.binaries).sum::<usize>());
                for run in runs.into_values().filter(|run| run.is_noticed) {
                    tests.push(run.tests);
                    times.push(run.ms);
                }
            }
        }
        for (order, (mut whole, mut tests, mut times, mut calls, mut binaries)) in
            ["plain", "first"].into_iter().zip(all)
        {
            let name = format!("weaken.{name}.{build}.{order}");
            let raw = whole.iter().map(u128::to_string).collect::<Vec<_>>().join(",");
            println!("measured {name}.total {} ms raw={raw}", percentile(&mut whole, 50));
            println!("measured {name}.tests.p50 {} tests/mistake", percentile(&mut tests, 50));
            println!("measured {name}.tests.p95 {} tests/mistake", percentile(&mut tests, 95));
            println!("measured {name}.failure.p50 {} ms/mistake", percentile(&mut times, 50));
            println!("measured {name}.failure.p95 {} ms/mistake", percentile(&mut times, 95));
            println!("measured {name}.cargo {} calls", percentile(&mut calls, 50));
            println!("measured {name}.binaries {} processes", percentile(&mut binaries, 50));
        }
    }
    println!("measured weaken.{name}.calibration {calibration} ms");
    let others = verdicts.iter().filter(|verdict| **verdict != verdicts[0]).count();
    println!("measured weaken.{name}.others {others} verdicts");
    println!("answered weaken.{name} = {}", verdicts[0]);
}

#[test]
#[ignore = "a measurement"]
fn weaken_order() {
    let place = Place::new("speed");
    let calibration = example(&place, 40);
    compare("example", &place, "HEAD~2", 5, calibration);
}

// This repository itself, at two commits with the same tests: calibrated with what the first changed, judged by the
// second.
#[test]
#[ignore = "a measurement"]
fn weaken_order_here() {
    if env::var_os("FORMAL_LONG").is_none() {
        return;
    }
    let place = Place::new("here");
    let clone = ["clone", "-q", "--shared", "--no-checkout", env!("CARGO_MANIFEST_DIR")];
    said(Command::new("git").args(clone).arg(place.here()));
    place.git(&["remote", "set-url", "origin", "https://github.com/kimjooyoon/formal"]);
    let [calibrated, judged] = ["63c93e6", "5687b7d"];
    place.git(&["checkout", "-q", "-B", "main", calibrated]);
    let start = Instant::now();
    let shown = place.weaken(&["calibrate", "HEAD~1"]);
    let calibration = start.elapsed().as_millis();
    assert_eq!(shown["ok"], true, "{shown}");
    println!("answered weaken.here.calibration = {shown}");
    place.git(&["checkout", "-q", "-B", "main", judged]);
    compare("here", &place, calibrated, 5, calibration);
}

// The test of this file beside copies of itself, as when several agents test at once.
#[test]
#[ignore = "a measurement"]
fn weaken_order_crowded() {
    const RUNS: usize = 80;
    let at_once = match env::var("FORMAL_CROWD") {
        Err(env::VarError::NotPresent) => 16,
        Ok(value) if matches!(value.as_str(), "2" | "4" | "8" | "16") => value.parse::<usize>().unwrap(),
        _ => panic!("FORMAL_CROWD must be 2, 4, 8 or 16"),
    };
    let busy = at_once * 3 / 4;
    let (mut failed, mut causes) = (0, BTreeMap::<String, usize>::new());
    let mut margins = Vec::new();
    let is_over = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..busy {
            scope.spawn(|| {
                while !is_over.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::black_box(0);
                }
            });
        }
        for _ in 0..RUNS / at_once {
            let start = |_| {
                let mut test = Command::new("nice");
                test.args(["-n", "19"]).arg(env::current_exe().unwrap());
                test.args(["--nocapture", "--exact", "what_the_first_tests_miss_all_tests_judge"])
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap()
            };
            let all: Vec<_> = (0..at_once).map(start).collect();
            for test in all {
                let done = test.wait_with_output().unwrap();
                failed += usize::from(!done.status.success());
                let said = String::from_utf8_lossy(&done.stdout).into_owned();
                margins.extend(said.lines().find_map(|line| line.split_once("margin ")?.1.parse::<i64>().ok()));
                let mut lines = said.lines().skip_while(|line| !line.contains("panicked at"));
                if let Some(place) = lines.next() {
                    let why = lines.take(3).collect::<Vec<_>>().join(" ");
                    *causes.entry(format!("{} {why}", place.rsplit("panicked at ").next().unwrap())).or_default() += 1;
                }
            }
        }
        is_over.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    causes.iter().for_each(|(cause, count)| println!("{count} {cause}"));
    println!("under mode=shared processes={at_once} sessions={at_once} at_once={at_once} span=test");
    println!("measured weaken.crowded.failed {failed} of-{RUNS}-runs");
    margins.sort_unstable();
    let shown = [0, margins.len() / 20, margins.len() / 2].map(|at| margins[at].to_string()).join(" ");
    println!("answered weaken.crowded.margin least, p5 and median = {shown} ms of {} runs", margins.len());
}
