use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use serde_json::{Value, json};

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

impl Place {
    fn new(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!("formal-calls-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        let here = root.join("here");
        fs::create_dir_all(here.join("src")).unwrap();
        for (file, text) in [
            ("Cargo.toml", "[package]\nname = \"here\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"),
            ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"here\"\nversion = \"0.1.0\"\n"),
            (".gitignore", "target\n"),
            (
                "src/lib.rs",
                "pub fn less(a: u8) -> bool {\n    a < 2\n}\n\n#[test]\nfn one() {\n    assert!(less(1));\n}\n",
            ),
        ] {
            fs::write(here.join(file), text).unwrap();
        }
        let gh = root.join("gh");
        let runs = json!([{
            "databaseId":1,"workflowName":"check","status":"completed","conclusion":"success",
            "startedAt":"2025-01-01T00:00:00Z","updatedAt":"2025-01-01T00:00:07Z"
        }]);
        let said = format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\n[ \"$1\" = run ] && echo '{runs}'\n",
            root.join("asked").display()
        );
        fs::write(&gh, said).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let place = Place(root);
        place.git(&["init", "-q", "-b", "main"]);
        place.git(&["remote", "add", "origin", "https://github.com/owner/here"]);
        place.commit();
        place.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        place
    }

    fn here(&self) -> PathBuf {
        self.0.join("here")
    }

    fn git(&self, args: &[&str]) {
        let git = ["-c", "user.name=test", "-c", "user.email=test@localhost"];
        assert!(Command::new("git").current_dir(self.here()).args(git).args(args).status().unwrap().success());
    }

    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "a change"]);
    }

    // Whatever is asked, the answer is one JSON value.
    fn call(&self, args: &[&str]) -> (bool, Value) {
        let path = format!("{}:{}", self.0.display(), std::env::var("PATH").unwrap());
        let mut call = Command::new(env!("CARGO_BIN_EXE_formal"));
        call.current_dir(self.here()).env("PATH", path).env("XDG_CACHE_HOME", self.0.join("cache"));
        let done = call.env_remove("FORMAL_ROOT").args(args).output().unwrap();
        let said = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("{args:?}: {done:?}"));
        (done.status.success(), said)
    }

    fn attacks(&self, text: &str) -> String {
        let file = self.0.join("attacks.txt");
        fs::write(&file, text).unwrap();
        file.display().to_string()
    }

    fn asked(&self) -> usize {
        fs::read_to_string(self.0.join("asked")).unwrap_or_default().lines().filter(|line| *line == "run").count()
    }
}

fn measured(name: &str, work: impl Fn()) {
    let start = Instant::now();
    work();
    println!("measured {name} {} ms", start.elapsed().as_millis());
}

const STALE: &str = "attack src/lib.rs: stale\n- a < 3\n+ a < 4\n";

#[test]
fn each_answer_and_each_error_is_one_value() {
    let place = Place::new("data");
    // Not every machine has one; what it gives is tested in tests/query.
    let analyzer = place.0.join("rust-analyzer");
    fs::write(&analyzer, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&analyzer, fs::Permissions::from_mode(0o755)).unwrap();
    for args in ["status", "test", "worktree list", "ci"] {
        let (done, said) = place.call(&args.split(' ').collect::<Vec<_>>());
        assert!(done && said["error"].is_null(), "{args}: {said}");
    }
    for (args, code) in [
        ("nothing", "no_tool"),
        ("graph --nav @:nothing", "io"),
        ("find", "no_tool"),
        ("find less", "command"),
        ("impact less", "command"),
        ("unused", "command"),
        ("graph nothing", "io"),
        ("ship", "no_tool"),
        ("ci --work", "not_a_work_branch"),
        ("worktree new A", "bad_name"),
        ("worktree remove gone", "no_worktree"),
        ("test 1", "bad_part"),
        ("trial blank nothing", "no_case"),
        ("trial void gone", "no_trial"),
        ("measure", "nothing_measured"),
    ] {
        let (done, said) = place.call(&args.split(' ').collect::<Vec<_>>());
        assert!(!done && said["error"] == code, "{args}: {said}");
    }
}

// What prints outside tests: only values, and what another program has said to its own caller.
const PRINTS: [&str; 13] = [
    "Ok(data) => writeln!(output, \"{{\\\"answer\\\":{data}}}\")?,",
    "Err(fault) => writeln!(output, \"{fault}\")?,",
    "[\"-\"] => Session::new(graph, crate::ship::around()?).stream(std::io::stdin().lock(), std::io::stdout().lock()),",
    "eprintln!(\"{}\", json!({\"warning\":\"hooks_kept\",\"why\":error.said}));",
    "eprintln!(\"{}\", json!({\"warning\":\"swaps\",\"memory_mib\":memory,\"needed_mib\":rules::MIN_MEMORY_MIB}));",
    "println!(\"{done}\");",
    "println!(\"{error}\");",
    "eprintln!(\"{error}\");",
    "[\"query\", \"-\"] => map::Map::workspace()?.query(std::io::stdin().lock(), std::io::stdout().lock()),",
    "return session(command, &calls, &kinds, std::io::stdin().lock(), std::io::stdout().lock());",
    "std::io::stdout().write_all(&line)?;",
    // To a program that it started.
    "writeln!(asked, \"{question}\")?;",
    "_ = writeln!(asked, \"{line}\");",
];

#[test]
fn nothing_prints_prose() {
    let mut folders = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut codes = 0;
    while let Some(folder) = folders.pop() {
        for path in fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()) {
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let Some(text) = path.extension().filter(|end| *end == "rs").map(|_| fs::read_to_string(&path).unwrap())
            else {
                continue;
            };
            for code in text.split("fault!(\"").skip(1).map(|rest| rest.split('"').next().unwrap()) {
                assert!(
                    code.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                    "{path:?}: {code}"
                );
                codes += 1;
            }
            let end = ["\nmod tests {", "\n#[test]"].iter().filter_map(|start| text.find(start)).min();
            let used = text[..end.unwrap_or(text.len())].lines().map(str::trim);
            for line in used.filter(|line| !line.starts_with("//")) {
                let prints = ["print!(", "println!(", "stdout()", "stderr()", "writeln!("];
                let is_print = prints.iter().any(|print| line.contains(print));
                assert!(!is_print || PRINTS.contains(&line), "{path:?} prints: {line}");
            }
        }
    }
    assert!(codes > 80, "{codes}");
}

#[test]
fn weaken_says_at_once_what_it_cant_use() {
    let place = Place::new("weaken");
    let said = |text: &str| place.call(&["weaken", &place.attacks(text)]);
    let (done, stale) = said(&format!("{STALE}attack src/gone.rs: gone\n- a\n+ b\n"));
    let errors: Vec<_> = stale["errors"].as_array().unwrap().iter().map(|one| [&one["error"], &one["file"]]).collect();
    assert!(!done && errors[0] == ["stale_attack", "src/lib.rs"] && errors[1][1] == "src/gone.rs", "{stale}");
    let (done, none) = said("atack src/lib.rs: x\n- a < 2\n+ a < 3\n");
    assert!(!done && none["error"] == "no_attacks", "{none}");
    let nowhere = place.call(&["weaken", "nowhere"]).1;
    assert!(nowhere["error"] == "io" && nowhere["file"].as_str().unwrap().ends_with("/nowhere"), "{nowhere}");
    assert_eq!(place.call(&["weaken"]), (true, json!({"ok":true,"tried":0})));
    assert!(!place.here().join("target/weaken").exists(), "nothing was copied or built");
}

#[test]
fn a_mistake_that_no_test_notices_is_no_failed_call() {
    let place = Place::new("verdict");
    let (done, said) = place.call(&["weaken", &place.attacks("attack src/lib.rs: most\n- a < 2\n+ a < 3\n")]);
    assert!(
        !done && said["error"] == "not_noticed" && said["missed"] == json!(["most"]) && said["tried"] == 1,
        "{said}"
    );
    assert!(place.call(&["weaken"]).0);
    // One record of 32 bytes for each tool and repository: its name, then how often it worked and failed.
    let times = fs::read(place.0.join("cache/formal/times")).unwrap();
    let weaken = times.chunks(32).find(|record| record.starts_with(b"weaken here\0")).unwrap();
    assert_eq!((weaken[16], weaken[20]), (2, 0), "worked twice, failed never");
}

#[test]
fn what_is_committed_but_not_published_is_tested() {
    let place = Place::new("local");
    let origin = place.0.join("origin/here");
    let bare = Command::new("git").args(["clone", "-q", "--bare"]).arg(place.here()).arg(&origin).status().unwrap();
    assert!(bare.success());
    place.git(&["remote", "set-url", "origin", &origin.display().to_string()]);
    assert_eq!(place.call(&["local"]), (true, json!({"ok":true,"unpublished":[]})));
    let code = |least: u8| {
        let text = format!(
            "pub fn less(a: u8) -> bool {{\n    a < {least}\n}}\n\n#[test]\nfn one() {{\n    assert!(less(1));\n}}\n"
        );
        fs::write(place.here().join("src/lib.rs"), text).unwrap();
        place.commit();
    };
    code(1);
    let (done, said) = place.call(&["local"]);
    assert!(!done && said["said"].as_str().unwrap().contains("test one ... FAILED"), "{said}");
    code(3);
    let (done, said) = place.call(&["local"]);
    assert!(done && said["unpublished"][0]["repo"] == "here", "{said}");
    place.git(&["push", "-q", "origin", "main"]);
    assert_eq!(place.call(&["local"]), (true, json!({"ok":true,"unpublished":[]})));
    place.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
    assert_eq!(place.call(&["local"]).1["unpublished"][0]["repo"], "here", "nothing is known to be published");
}

const ELSEWHERE: (&str, &str, &str) = if cfg!(target_os = "linux") {
    ("macos", "aarch64-apple-darwin", r#"target_os = "macos""#)
} else {
    ("linux", "x86_64-unknown-linux-gnu", r#"target_os = "linux""#)
};

fn has_elsewhere() -> bool {
    let said =
        Command::new("rustc").args(["--print", "target-libdir", "--target", ELSEWHERE.1]).output().unwrap().stdout;
    PathBuf::from(String::from_utf8(said).unwrap().trim()).is_dir()
}

#[test]
fn what_only_the_other_system_compiles_is_checked() {
    let place = Place::new("elsewhere");
    let (done, said) = place.call(&["test"]);
    let is_checked = said["ran"].as_array().unwrap().iter().any(|ran| ran["system"] == ELSEWHERE.0);
    assert!(done && is_checked == has_elsewhere(), "{said}");
    let code = fs::read_to_string(place.here().join("src/lib.rs")).unwrap();
    let there = format!("\n#[cfg(all(test, {}))]\nfn two() {{\n    libc::getpid();\n}}\n", ELSEWHERE.2);
    fs::write(place.here().join("src/lib.rs"), code + &there).unwrap();
    let (done, said) = place.call(&["test"]);
    assert_eq!(done, !has_elsewhere(), "{said}");
    let errors = said["said"].as_str().unwrap_or_default().matches("error[").count();
    assert!(done || said["system"] == ELSEWHERE.0 && errors == 1, "{said}");
}

#[test]
fn ci_waits_once_for_each_pushed_commit() {
    let place = Place::new("ci");
    let first = place.call(&["ci"]);
    assert!(first.0 && first.1["repos"][0]["seconds"] == 7, "{}", first.1);
    let asked = place.asked();
    let kept =
        |file: &str| String::from_utf8_lossy(&fs::read(place.0.join("cache/formal").join(file)).unwrap()).into_owned();
    assert!(kept("times").contains("run here"));
    assert_eq!(kept("builds"), format!("{}\n", place.here().canonicalize().unwrap().display()));
    assert_eq!((place.call(&["ci"]), place.asked()), (first, asked), "what passed is known");
    place.commit();
    let (done, said) = place.call(&["ci"]);
    assert!(!done && said["error"] == "not_pushed" && said["repo"] == "here", "{said}");
    assert_eq!(place.asked(), asked);
    place.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let gh = fs::read_to_string(place.0.join("gh")).unwrap();
    fs::write(place.0.join("gh"), gh.replace("success", "failure")).unwrap();
    assert!(!place.call(&["ci"]).0);
    fs::write(place.0.join("gh"), gh).unwrap();
    assert!(place.call(&["ci"]).0 && place.asked() > asked, "a failure isn't kept");
}

#[test]
#[ignore = "a measurement"]
fn weaken_calls() {
    let place = Place::new("weaken-speed");
    measured("weaken.unchanged", || assert!(place.call(&["weaken"]).0));
    let place = Place::new("weaken-stale");
    let stale = place.attacks(STALE);
    measured("weaken.stale", || assert!(!place.call(&["weaken", &stale]).0));
}

#[test]
#[ignore = "a measurement"]
fn test_calls() {
    let place = Place::new("test-speed");
    for name in ["first", "again"] {
        let (done, said) = place.call(&["test"]);
        assert!(done, "{said}");
        for ran in said["ran"].as_array().unwrap() {
            println!("measured test.{name}.{} {} s", ran["cargo"].as_str().unwrap(), ran["seconds"]);
        }
        let code = fs::read_to_string(place.here().join("src/lib.rs")).unwrap();
        fs::write(place.here().join("src/lib.rs"), code + "\npub fn more() {}\n").unwrap();
    }
}

#[test]
#[ignore = "a measurement"]
fn ci_calls() {
    let place = Place::new("ci-speed");
    measured("ci.first", || assert!(place.call(&["ci"]).0));
    measured("ci.again", || assert!(place.call(&["ci"]).0));
}
