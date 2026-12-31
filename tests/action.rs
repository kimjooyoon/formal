use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

const ACTION: &str = include_str!("../action.yml");
const COMMIT: &str = "a346fa0274c29cfcdd2008ff6860fcbf4026c166";

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn steps() -> Vec<&'static str> {
    ACTION.split("\n    - ").skip(1).collect()
}

// A step of the action, as GitHub gives it to the shell.
fn script(of: &str) -> String {
    let step = steps().into_iter().find(|step| step.contains(of) && step.contains("      run: |\n")).unwrap();
    let (_, script) = step.split_once("      run: |\n").unwrap();
    script.lines().map(|line| line.strip_prefix("        ").unwrap_or(line)).collect::<Vec<_>>().join("\n")
}

const FIRST: &str = "id: state";
const MAIN: &str = "SHA256: ";

impl Place {
    // The release and Cargo are played: each gives a tool that writes down who made it and what it finds in target/.
    fn new(name: &str) -> Place {
        let root = env::temp_dir().join(format!("formal-action-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let place = Place(root.canonicalize().unwrap());
        let root = place.0.display();
        let tool = |from: &str| format!("echo {from} \"$@\" $(ls '{root}/here/target') >> '{root}/said'");
        program(&place.0.join("release"), &tool("downloaded"));
        program(&place.0.join("source"), &tool("built"));
        program(
            &place.0.join("bin/curl"),
            // It is no program yet, as what curl writes.
            &format!("while [ \"$1\" != -o ]; do shift; done\ncat '{root}/release' > \"$2\""),
        );
        let cargo = format!(
            "[ \"$1\" = metadata ] && echo '{{\"packages\":[{{\"name\":\"here\"}},{{\"name\":\"tools\"}}]}}'\n\
             [ \"$1\" = tree ] && printf 'here v1.0\\n\\ntools v1.0\\n'\n\
             [ \"$1\" = build ] || exit 0\nmkdir -p target/debug\ncp '{root}/source' target/debug/formal"
        );
        program(&place.0.join("bin/cargo"), &cargo);
        place
    }

    fn sum(&self) -> String {
        let said = Command::new("shasum").args(["-a", "256"]).arg(self.0.join("release")).output().unwrap().stdout;
        String::from_utf8(said).unwrap().split(' ').next().unwrap().into()
    }

    // What the tool wrote down, with these files in target/ before.
    fn run(&self, sum: &str, kept: &[&str]) -> Vec<String> {
        let (here, said) = (self.0.join("here"), self.0.join("said"));
        _ = fs::remove_dir_all(&here);
        _ = fs::remove_file(&said);
        // Each run has a machine of its own.
        _ = fs::remove_file(self.0.join("formal"));
        fs::create_dir_all(here.join("target")).unwrap();
        for name in kept {
            fs::write(here.join("target").join(name), "").unwrap();
        }
        let lock =
            format!("[[package]]\nname = \"formal\"\nsource = \"git+https://github.com/kimjooyoon/formal#{COMMIT}\"\n");
        fs::write(here.join("Cargo.lock"), lock).unwrap();
        self.step(MAIN, &[("SHA256", sum)]);
        fs::read_to_string(said).unwrap().lines().map(str::to_string).collect()
    }

    fn step(&self, of: &str, env: &[(&str, &str)]) -> String {
        let path = format!("{}:{}", self.0.join("bin").display(), env::var("PATH").unwrap());
        let mut bash = Command::new("bash");
        bash.args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &script(of)]).current_dir(self.0.join("here"));
        bash.env("RUNNER_TEMP", &self.0).env("RUNNER_OS", "Linux").env("RUNNER_ARCH", "X64").env("PATH", path);
        // This test itself may run in the action.
        for name in ["RUN", "PART", "NEAR", "IS_KEPT", "SHA256", "ImageOS"] {
            bash.env_remove(name);
        }
        let done = bash.envs(env.iter().copied()).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8(done.stdout).unwrap()
    }

    // What the first step finds out for this event: the neighbours, and the keys of the caches.
    fn state(&self, event: &str, reference: &str) -> (String, Vec<String>) {
        let answers = self.0.join("answers");
        _ = fs::remove_file(&answers);
        _ = fs::remove_dir_all(self.0.join(".cargo"));
        let env = [
            ("GITHUB_EVENT_NAME", event),
            ("GITHUB_REF", reference),
            ("GITHUB_SHA", COMMIT),
            ("GITHUB_OUTPUT", answers.to_str().unwrap()),
            ("CACHE", "check"),
            ("INSTALL", ""),
        ];
        self.step(FIRST, &env);
        let answers = fs::read_to_string(answers).unwrap();
        let mut answers = answers.lines().map(|line| line.split_once('=').unwrap().1.to_string());
        (answers.next().unwrap(), answers.collect())
    }
}

#[test]
fn only_a_tool_with_the_sum_that_the_caller_pins_is_run() {
    let place = Place::new("sums");
    let from = |sum: &str| {
        let mut from: Vec<String> =
            place.run(sum, &[]).iter().map(|line| line.split(' ').next().unwrap().to_string()).collect();
        from.dedup();
        from
    };
    let sum = place.sum();
    assert_eq!(from(&sum), ["downloaded"]);
    for other in ["", &"0".repeat(64), &sum[1..], &COMMIT.repeat(2)] {
        assert_eq!(from(other), ["built"], "{other:?}");
    }
    program(&place.0.join("release"), "exit 0");
    assert_eq!(from(&sum), ["built"], "the release was changed");
}

#[test]
fn a_pin_matches_only_the_exact_new_or_retained_asset() {
    let place = Place::new("two-tags");
    let sum = place.sum();
    let base = "https://github.com/kimjooyoon/formal/releases/download";
    let name = format!("formal-{COMMIT}-Linux-X64");
    let new = format!("{base}/tool-{COMMIT}/{name}");
    let old = format!("{base}/tools/{name}");
    for (mode, origin, expected) in [
        ("new", "downloaded", vec![&new]),
        ("retained", "downloaded", vec![&new, &old]),
        ("absent", "built", vec![&new, &old]),
        ("changed", "built", vec![&new]),
        ("other", "built", vec![&new, &old]),
    ] {
        program(
            &place.0.join("bin/curl"),
            &format!(
                r#"
          while [ "$1" != -o ]; do shift; done
          echo "$3" >> "$RUNNER_TEMP/read"
          case "{mode}:$3" in
          "new:{new}"|"retained:{old}") cat "$RUNNER_TEMP/release" > "$2";;
          "changed:{new}"|"other:{old}") echo other > "$2";;
          *) exit 1;;
          esac"#
            ),
        );
        fs::write(place.0.join("read"), "").unwrap();
        assert!(place.run(&sum, &[]).iter().all(|s| s.starts_with(origin)));
        let read = fs::read_to_string(place.0.join("read")).unwrap();
        assert_eq!(read.lines().collect::<Vec<_>>(), expected, "{mode}");
    }
}

#[test]
fn no_kept_verdict_reaches_the_tool() {
    let place = Place::new("kept");
    let said = place.run("", &["tested", "attacked", "passed"]);
    assert_eq!(said.len(), 4, "{said:?}");
    for line in said {
        assert!(
            !["tested", "attacked", "passed"].iter().any(|kept| line.split(' ').any(|word| word == *kept)),
            "{line}"
        );
    }
}

#[test]
fn a_part_leaves_the_rest_to_the_other_jobs() {
    let place = Place::new("parts");
    let asked = |part: &str| {
        place.run("", &[]);
        fs::remove_file(place.0.join("said")).unwrap();
        let said = place.step(MAIN, &[("PART", part)]);
        let calls = fs::read_to_string(place.0.join("said")).unwrap();
        let tools = ["attack", "check", "setup", "test"];
        let mut all: Vec<String> = calls.lines().map(|line| line.split_once(' ').unwrap().1.to_string()).collect();
        all.sort();
        assert!(all.iter().all(|call| tools.iter().any(|tool| call.starts_with(tool))));
        (said.trim_end().split(' ').nth(2).unwrap().to_string(), all.len(), all.pop().unwrap())
    };
    let is = |(by, calls, last): (String, usize, String), wanted: (&str, usize, &str)| {
        assert!(by == wanted.0 && calls == wanted.1 && last.starts_with(wanted.2), "{by} {calls} {last}");
    };
    is(asked(""), ("checks", 4, "test"));
    is(asked("lint"), ("checks:lint", 4, "test lint"));
    is(asked("1/3"), ("checks:1/3", 1, "test 1/3"));
}

#[test]
fn only_what_was_compiled_of_others_is_kept() {
    let place = Place::new("compiled");
    place.run("", &["packages"]);
    let target = place.0.join("here/target");
    let lay = || {
        for name in ["debug/build/near", "debug/build/other", "debug/build/here", "debug/build/formal", "attack/1/src"]
        {
            fs::create_dir_all(target.join(name)).unwrap();
        }
        for name in ["debug/.cargo-lock", "debug/here", "weaken-order"] {
            fs::write(target.join(name), "").unwrap();
        }
    };
    let list = |folder: &str| {
        let entries = fs::read_dir(target.join(folder)).unwrap().map(|entry| entry.unwrap().file_name());
        let mut names: Vec<String> = entries.map(|name| name.into_string().unwrap()).collect();
        names.sort();
        names.join(" ")
    };
    lay();
    let said = place.step(
        MAIN,
        &[("GITHUB_SHA", COMMIT), ("NEAR", "near:3c"), ("RUN", "touch target/tested target/attacked target/passed")],
    );
    let nothing = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    assert!(said.ends_with(&format!("::notice title=tested::{COMMIT} commands {nothing} near:3c\n")), "{said}");
    assert_eq!([list("."), list("debug"), list("debug/build")], ["debug packages", "build", "other"]);
    lay();
    fs::write(target.join("packages"), "other 1.0.0 registry\n").unwrap();
    place.step(MAIN, &[("IS_KEPT", "true"), ("RUN", "touch target/$(ls target/debug/build | tr ' \n' '--')")]);
    assert!(list(".").contains(" formal-here-near- "), "what the lock doesn't name goes first: {}", list("."));
}

const LOCK: &str = "version = 4\n\n[[package]]\nname = \"far\"\nversion = \"1.0.0\"\nsource = \"registry\"\n\n\
    [[package]]\nname = \"formal\"\nversion = \"0.1.0\"\nsource = \"git+https://github.com/kimjooyoon/formal#1a\"\n\n\
    [[package]]\nname = \"lines\"\nversion = \"0.1.0\"\nsource = \"git+https://github.com/kimjooyoon/lines#2b\"\n";

impl Place {
    // A repository that uses `lines`, which has the branch work/one; `formal` doesn't.
    fn neighbours(name: &str) -> Place {
        let place = Place::new(name);
        let git = "echo \"$@\" >> \"$RUNNER_TEMP/git\"\ncase \"$*\" in\n\
            \"ls-remote https://github.com/kimjooyoon/lines refs/heads/work/one\") echo 3c ;;\n\
            clone*) for to; do :; done; mkdir -p \"$to\" ;;\n*rev-parse*) echo 3c ;;\nls-files*) echo Cargo.toml ;;\nesac";
        program(&place.0.join("bin/git"), git);
        let here = place.0.join("here");
        fs::create_dir_all(here.join(".github/workflows")).unwrap();
        fs::write(here.join(".github/workflows/check.yml"), "jobs:\n").unwrap();
        fs::write(here.join("Cargo.toml"), "").unwrap();
        fs::write(here.join("Cargo.lock"), LOCK).unwrap();
        place
    }
}

#[test]
fn a_branch_meets_the_branches_of_its_name() {
    let place = Place::neighbours("near");
    let (near, _) = place.state("push", "refs/heads/work/one");
    assert_eq!(near, "lines:3c");
    let config = fs::read_to_string(place.0.join(".cargo/config.toml")).unwrap();
    let folder = place.0.join("lines").display().to_string();
    assert_eq!(config, format!("patch.\"https://github.com/kimjooyoon/lines\".lines.path = \"{folder}\"\n"));
    for (event, reference) in
        [("push", "refs/heads/main"), ("push", "refs/heads/work/two"), ("pull_request", "refs/heads/work/one")]
    {
        let (near, _) = place.state(event, reference);
        assert_eq!(near, "", "{event} {reference}");
        assert!(!place.0.join(".cargo").exists());
    }
}

#[test]
fn a_cache_is_named_by_what_was_compiled() {
    let place = Place::neighbours("names");
    let keys = |file: &str, text: &str| {
        let path = place.0.join("here").join(file);
        let before = fs::read(&path).unwrap_or_default();
        fs::write(&path, text).unwrap();
        let (_, keys) = place.state("push", "refs/heads/main");
        fs::write(&path, before).unwrap();
        keys[..3].to_vec()
    };
    let known = keys("Cargo.lock", LOCK);
    assert!(known[2].starts_with(&format!("{}-", known[1])) && known[1].starts_with(&format!("{}-", known[0])));
    assert_eq!(keys("lib.rs", "new"), known, "the code");
    assert_eq!(keys("Cargo.lock", &LOCK.replace("#1a", "#1b")), known, "the tool");
    let pinned = "jobs:\n      - uses: kimjooyoon/formal@1a\n          sha256: 5\n";
    assert_eq!(keys(".github/workflows/check.yml", pinned), known, "the pin of the tool");
    let ours = keys("Cargo.lock", &LOCK.replace("#2b", "#2c"));
    assert!(ours[..2] == known[..2] && ours[2] != known[2], "a package of ours");
    for (file, text) in [
        ("Cargo.lock", LOCK.replace("1.0.0", "1.0.1")),
        ("Cargo.toml", "[profile.dev]\n".into()),
        (".github/workflows/check.yml", "jobs: other\n".into()),
    ] {
        let others = keys(file, &text);
        assert!(others[0] == known[0] && others[1] != known[1], "{file}");
    }
    let (_, near) = place.state("push", "refs/heads/work/one");
    assert!(near[1] == known[1] && near[2] != known[2], "what is compiled from a neighbour's folder isn't kept");
}

#[test]
fn only_a_push_to_the_default_or_a_work_branch_has_a_cache() {
    let cached: Vec<&str> = steps().into_iter().filter(|step| step.contains("actions/cache")).collect();
    let only = "if: github.event_name == 'push' && (github.ref == format('refs/heads/{0}', github.event.repository.default_branch) || startsWith(github.ref, 'refs/heads/work/'))";
    assert_eq!(cached.len(), 4);
    for step in cached {
        let condition = step.lines().map(str::trim).find(|line| line.starts_with("if: ")).unwrap();
        let rest = condition.strip_prefix(only).unwrap_or_else(|| panic!("{condition}"));
        assert!(rest.is_empty() || rest.starts_with(" && ") && !rest.contains("||"), "{rest}");
        let (_, commit) = step.split_once("actions/cache/").unwrap().1.split_once('@').unwrap();
        let commit = commit.lines().next().unwrap();
        assert!(commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()), "{commit}");
    }
}

#[test]
fn no_text_from_elsewhere_gets_into_a_script() {
    let workflows = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut texts = vec![ACTION.to_string()];
    texts.extend(fs::read_dir(workflows).unwrap().map(|file| fs::read_to_string(file.unwrap().path()).unwrap()));
    for text in texts {
        assert!(!text.contains("pull_request_target") && !text.contains("self-hosted"));
        let mut script = None;
        for line in text.lines() {
            let column = line.len() - line.trim_start().len();
            if script.is_some_and(|start| !line.is_empty() && column <= start) {
                script = None;
            }
            let is_run = line.trim_start().trim_start_matches("- ").starts_with("run: ");
            assert!(!(is_run || script.is_some()) || !line.contains("${{"), "{line}");
            if is_run {
                script = Some(column);
            }
        }
    }
}
