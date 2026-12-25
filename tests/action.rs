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

// The last step of the action, as GitHub gives it to the shell.
fn script() -> String {
    let (_, script) = ACTION.rsplit_once("      run: |\n").unwrap();
    script.lines().map(|line| line.strip_prefix("        ").unwrap_or(line)).collect::<Vec<_>>().join("\n")
}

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
            &format!("while [ \"$1\" != -o ]; do shift; done\ncp '{root}/release' \"$2\""),
        );
        let cargo =
            format!("[ \"$1\" = build ] || exit 0\nmkdir -p target/debug\ncp '{root}/source' target/debug/formal");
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
        fs::create_dir_all(here.join("target")).unwrap();
        for name in kept {
            fs::write(here.join("target").join(name), "").unwrap();
        }
        let lock =
            format!("[[package]]\nname = \"formal\"\nsource = \"git+https://github.com/kimjooyoon/formal#{COMMIT}\"\n");
        fs::write(here.join("Cargo.lock"), lock).unwrap();
        let path = format!("{}:{}", self.0.join("bin").display(), env::var("PATH").unwrap());
        let mut bash = Command::new("bash");
        bash.args(["--noprofile", "--norc", "-eo", "pipefail", "-c", &script()]).current_dir(here).env("PATH", path);
        bash.env("RUNNER_TEMP", &self.0).env("RUNNER_OS", "Linux").env("RUNNER_ARCH", "X64").env("SHA256", sum);
        let done = bash.output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        fs::read_to_string(said).unwrap().lines().map(str::to_string).collect()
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
fn only_a_push_to_the_default_branch_has_a_cache() {
    let steps: Vec<&str> = ACTION.split("\n    - ").skip(1).collect();
    let cached: Vec<&&str> = steps.iter().filter(|step| step.contains("actions/cache")).collect();
    let only = "if: github.event_name == 'push' && github.ref == format('refs/heads/{0}', github.event.repository.default_branch)\n";
    assert_eq!(cached.len(), 1);
    assert!(cached[0].starts_with(only), "{}", cached[0]);
}
