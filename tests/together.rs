use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use std::{fs, thread};

#[allow(dead_code)]
#[path = "../src/rules.rs"]
mod rules;

const OWNER: &str = "https://github.com/owner";

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

// The tool that a lock names: it writes down which one it is and what it is asked. The one in `strict` refuses what the
// others don't.
const PLAYED: &str = "shift\ncommit=$(sed -n 's|.*owner/formal#\\([0-9a-f]*\\)\"|\\1|p' Cargo.lock)\n\
    around=$(dirname \"$PWD\")\necho \"$commit $*\" >> \"$around/tools\"\n\
    if [ \"$1\" = check ] && [ \"$commit\" = \"$(cat \"$around/strict\" 2> /dev/null)\" ] && [ -n \"$commit\" ]; then\n\
    echo 'error: AGENTS.md is out of date'\nexit 1\nfi\n";

impl Place {
    // `up` uses `low`. GitHub, its CI and the provers are played by files and scripts here.
    fn new(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!("formal-together-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let place = Place(root.canonicalize().unwrap());
        let root = &place.0;
        let git = format!(
            "[user]\nname = test\nemail = test@localhost\n[init]\ndefaultBranch = main\n[url \"file://{}/origin/\"]\ninsteadOf = {OWNER}/\n",
            root.display()
        );
        write(&root.join("gitconfig"), &git);
        // The folder may be within this repository, whose alias would be asked.
        write(&root.join(".cargo/config.toml"), "[alias]\nformal = \"played\"\n");
        let run = r#"[{"id":1,"workflow":"check","status":"completed","conclusion":"success","seconds":7}]"#;
        let provers = format!("cache/formal/{}", rules::RATTLE_COMMIT);
        for (file, script) in [
            ("bin/gh", format!("[ \"$1\" = run ] && echo '{run}'\nexit 0")),
            ("bin/cargo-played", format!("{PLAYED}exec '{}' \"$@\"", env!("CARGO_BIN_EXE_formal"))),
            (&format!("{provers}/antt"), format!("test ! -e '{}'", root.join("broken").display())),
            (&format!("{provers}/z3"), "exit 1".into()),
        ] {
            let path = root.join(file);
            write(&path, &format!("#!/bin/sh\n{script}\n"));
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for (name, uses, code) in [
            ("low", String::new(), "pub fn cost() -> u32 {\n    1\n}\n"),
            (
                "up",
                format!("low = {{ git = \"{OWNER}/low\" }}\n"),
                "#[test]\nfn cost() {\n    assert!(low::cost() > 0);\n}\n",
            ),
        ] {
            place.repository(name, &uses, code);
        }
        place
    }

    fn repository(&self, name: &str, uses: &str, code: &str) {
        let here = self.0.join(name);
        let package = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\n{uses}"
        );
        write(&here.join("Cargo.toml"), &package);
        write(&here.join("src/lib.rs"), code);
        write(&here.join(".gitignore"), "/.tools\n/target/\n");
        write(&here.join("spec/attacks.txt"), "");
        write(&here.join("spec/antt/src/Lib.antt"), "-- Nothing.\n");
        self.good(name, "git", &["init", "-q"]);
        self.good(name, "git", &["remote", "add", "origin", &format!("{OWNER}/{name}")]);
        self.good(name, "cargo", &["generate-lockfile"]);
        self.good(name, "git", &["add", "."]);
        self.good(name, "git", &["commit", "-q", "-m", "first"]);
        self.good(".", "git", &["clone", "-q", "--bare", name, &format!("origin/{name}")]);
        self.good(name, "git", &["fetch", "-q"]);
        self.good(name, "formal", &["gen"]);
        self.good(name, "git", &["add", "."]);
        self.good(name, "git", &["commit", "-q", "-m", "generated"]);
        self.good(name, "git", &["push", "-q", "origin", "main"]);
    }

    fn call(&self, folder: &str, program: &str, args: &[&str]) -> Output {
        self.command(folder, program, args).output().unwrap()
    }

    fn command(&self, folder: &str, program: &str, args: &[&str]) -> Command {
        let program = if program == "formal" { env!("CARGO_BIN_EXE_formal") } else { program };
        let path = format!("{}:{}", self.0.join("bin").display(), std::env::var("PATH").unwrap());
        let mut call = Command::new(program);
        call.current_dir(self.0.join(folder)).args(args).env("PATH", path).env_remove("FORMAL_ROOT");
        call.env("XDG_CACHE_HOME", self.0.join("cache")).env("GIT_CONFIG_GLOBAL", self.0.join("gitconfig"));
        call.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true").env_remove("CI");
        call
    }

    fn good(&self, folder: &str, program: &str, args: &[&str]) -> String {
        let output = self.call(folder, program, args);
        assert!(output.status.success(), "{folder}: {program} {args:?}: {}", text(&output));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

// While the others work: a lock file without the address of `low` is that of a test against its folder.
fn leaks(place: &Place, is_over: &AtomicBool) -> usize {
    let (mut leaks, mut last) = (0, false);
    while !is_over.load(Relaxed) {
        let lock = fs::read_to_string(place.0.join("up/Cargo.lock")).unwrap_or_default();
        let is_wrong = !lock.contains(&format!("source = \"git+{OWNER}/low#"));
        leaks += usize::from(is_wrong && last);
        last = is_wrong;
        thread::sleep(Duration::from_millis(5));
    }
    leaks
}

#[test]
fn agents_test_and_ship_side_by_side() {
    let place = Place::new("ships");
    fs::write(place.0.join("low/src/lib.rs"), "pub fn cost() -> u32 {\n    2\n}\n").unwrap();
    let is_over = AtomicBool::new(false);
    let (seen, said) = thread::scope(|scope| {
        let seen = scope.spawn(|| leaks(&place, &is_over));
        let calls = [("low", &["local"][..]), ("up", &["local"]), ("low", &["ship", "one"]), ("low", &["ship", "two"])];
        let calls = calls.map(|(folder, args)| scope.spawn(|| place.call(folder, "formal", args)));
        let said = calls.map(|call| call.join().unwrap());
        is_over.store(true, Relaxed);
        (seen.join().unwrap(), said)
    });
    for output in &said {
        assert!(output.status.success(), "{}", said.iter().map(text).collect::<Vec<_>>().join("\n--\n"));
    }
    assert_eq!(seen, 0);
    let low = place.good("low", "git", &["rev-parse", "HEAD"]);
    for name in ["low", "up"] {
        assert_eq!(place.good(name, "git", &["status", "--short"]), "");
        assert_eq!(
            place.good(name, "git", &["rev-parse", "HEAD"]),
            place.good(name, "git", &["rev-parse", "origin/main"])
        );
    }
    for commit in place.good("up", "git", &["rev-list", "HEAD"]).lines() {
        let lock = place.good("up", "git", &["show", &format!("{commit}:Cargo.lock")]);
        assert!(lock.contains(&format!("source = \"git+{OWNER}/low#")), "{lock}");
    }
    assert!(fs::read_to_string(place.0.join("up/Cargo.lock")).unwrap().contains(&low), "it uses what was shipped");
}

#[test]
fn what_changes_during_a_ship_is_not_committed_unchecked() {
    let place = Place::new("edit");
    let up = place.0.join("up");
    let good = fs::read_to_string(up.join("src/lib.rs")).unwrap();
    let edit = |file: &str| {
        let test = format!(
            "\n#[test]\nfn slow() {{\n    let now = format!(\"{{:?}}\", std::time::Instant::now());\n    std::fs::create_dir_all(\"tools\").unwrap();\n    std::fs::write(\"{file}\", now).unwrap();\n}}\n"
        );
        fs::write(up.join("src/lib.rs"), good.clone() + &test).unwrap();
    };
    let before = place.good("up", "git", &["rev-parse", "HEAD"]);
    // One is code, whose tests have to run again; the other is only seen in what would be committed.
    for file in ["other.txt", "tools/other.bin"] {
        edit(file);
        let said = place.call("up", "formal", &["ship", "one"]);
        let conflict = format!("conflict {{\"changed\":[\"{file}\"]}}");
        assert!(!said.status.success() && text(&said).contains(&conflict), "{}", text(&said));
        assert_eq!(place.good("up", "git", &["rev-parse", "HEAD"]), before);
        assert_eq!(place.good("up", "git", &["diff", "--cached", "--name-only"]), "", "nothing is staged for others");
        assert!(up.join(file).exists());
    }
    fs::write(up.join("src/lib.rs"), &good).unwrap();
    place.good("up", "formal", &["ship", "two"]);
    place.good("up", "git", &["show", "origin/main:other.txt"]);
}

#[test]
fn what_passed_before_decides_nothing_in_ci() {
    let place = Place::new("stamps");
    let broken = place.0.join("broken");
    // The path may be longer than a line.
    let code = format!(
        "#[test]\n#[rustfmt::skip]\nfn whole() {{\n    assert!(!std::path::Path::new({:?}).exists());\n}}\n",
        broken.display().to_string()
    );
    fs::write(place.0.join("low/src/lib.rs"), code).unwrap();
    let tools = ["test", "attack", "check"];
    for tool in tools {
        place.good("low", "formal", &[tool]);
    }
    fs::write(&broken, "").unwrap();
    for tool in tools {
        assert_eq!(place.good("low", "formal", &[tool]), "ok", "{tool} knows here that this code has passed");
        let in_ci = place.command("low", "formal", &[tool]).env("CI", "true").output().unwrap();
        assert!(!in_ci.status.success(), "{tool} believes in CI what lies in target/: {}", text(&in_ci));
    }
}

#[test]
fn a_shipped_workflow_names_the_commit_and_the_sum_of_the_tool() {
    let place = Place::new("pins");
    place.repository("formal", "", "//! The tool.\n");
    let manifest = fs::read_to_string(place.0.join("up/Cargo.toml")).unwrap();
    write(&place.0.join("up/Cargo.toml"), &format!("{manifest}formal = {{ git = \"{OWNER}/formal\" }}\n"));
    place.good("up", "cargo", &["generate-lockfile"]);
    let workflow = |of_action: &str| format!("steps:\n  - uses: owner/formal@{of_action}\n  - run: true\n");
    write(&place.0.join("up/.github/workflows/check.yml"), &workflow("main"));
    let sum = "5".repeat(64);
    let built = |commit: &str| {
        let gh = format!(
            "#!/bin/sh\ncase \"$*\" in\n\"run list --commit {commit} --workflow tool.yml \"*) echo 7 ;;\n\"run view 7 --log\"*) printf 'publish\\tbuild\\t2026Z %s  formal-%s-Linux-X64\\n' {sum} {commit} ;;\nesac\n"
        );
        fs::write(place.0.join("bin/gh"), gh).unwrap();
    };
    let shipped = |message: &str| {
        place.good("up", "formal", &["ship", message]);
        place.good("up", "git", &["show", "origin/main:.github/workflows/check.yml"]) + "\n"
    };
    let first = place.good("formal", "git", &["rev-parse", "HEAD"]);
    built(&first);
    let with_sum = |commit: &str| workflow(&format!("{commit}\n    with:\n      sha256: {sum}"));
    assert_eq!(shipped("one"), with_sum(&first));

    fs::write(place.0.join("formal/src/lib.rs"), "//! The newer tool.\n").unwrap();
    for args in [&["commit", "-q", "-a", "-m", "newer"][..], &["push", "-q", "origin", "main"]] {
        place.good("formal", "git", args);
    }
    let second = place.good("formal", "git", &["rev-parse", "HEAD"]);
    assert_eq!(shipped("two"), workflow(&second), "the sum of another commit doesn't stay");
    built(&second);
    assert_eq!(shipped("three"), with_sum(&second), "built meanwhile");
    built("none");
    write(&place.0.join("up/src/more.txt"), "more\n");
    assert_eq!(shipped("four"), with_sum(&second), "a known sum isn't asked again");
}

#[test]
fn the_tool_of_the_new_lock_judges_before_anything_is_pushed() {
    let place = Place::new("judge");
    place.repository("formal", "", "//! The tool.\n");
    let manifest = fs::read_to_string(place.0.join("up/Cargo.toml")).unwrap();
    write(&place.0.join("up/Cargo.toml"), &format!("{manifest}formal = {{ git = \"{OWNER}/formal\" }}\n"));
    place.good("up", "cargo", &["generate-lockfile"]);
    place.good("up", "formal", &["ship", "one"]);
    fs::write(place.0.join("formal/src/lib.rs"), "//! The newer tool.\n").unwrap();
    for args in [&["commit", "-q", "-a", "-m", "newer"][..], &["push", "-q", "origin", "main"]] {
        place.good("formal", "git", args);
    }
    let newer = place.good("formal", "git", &["rev-parse", "HEAD"]);
    write(&place.0.join("strict"), &newer);
    fs::write(place.0.join("low/src/lib.rs"), "pub fn cost() -> u32 {\n    2\n}\n").unwrap();
    fs::remove_file(place.0.join("tools")).unwrap();
    let published = || ["low", "up"].map(|name| place.good(name, "git", &["ls-remote", "origin", "refs/heads/main"]));
    let before = published();
    let refused = place.call("low", "formal", &["ship", "two"]);
    let said = text(&refused);
    assert!(!refused.status.success() && said.contains("AGENTS.md is out of date"), "{said}");
    assert!(said.contains("the formal that Cargo.lock names from now on refuses this"), "{said}");
    assert_eq!(published(), before, "`low` alone isn't pushed either");
    assert_eq!(place.good("up", "git", &["status", "--short"]), "", "the lock is as before");
    assert_eq!(place.good("low", "git", &["status", "--short"]), "M src/lib.rs", "the change is still there");

    fs::remove_file(place.0.join("strict")).unwrap();
    place.good("low", "formal", &["ship", "three"]);
    let tools = fs::read_to_string(place.0.join("tools")).unwrap();
    // `low` has no tool in its lock.
    let of_up: Vec<&str> = tools.lines().filter(|line| !line.starts_with(' ')).collect();
    assert!(of_up.iter().all(|line| line.starts_with(&newer)), "{tools}");
    for asked in [" gen", " check", " ship --push three"] {
        assert!(of_up.iter().any(|line| line.ends_with(asked)), "{tools}");
    }
}
