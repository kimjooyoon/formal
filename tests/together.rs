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
            ("bin/cargo-played", format!("shift\nexec '{}' \"$@\"", env!("CARGO_BIN_EXE_formal"))),
            (&format!("{provers}/antt"), "exit 0".into()),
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
            let here = root.join(name);
            let package = format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n[dependencies]\n{uses}"
            );
            write(&here.join("Cargo.toml"), &package);
            write(&here.join("src/lib.rs"), code);
            write(&here.join(".gitignore"), "/.tools\n/target/\n");
            write(&here.join("spec/attacks.txt"), "");
            write(&here.join("spec/antt/src/Lib.antt"), "-- Nothing.\n");
            place.good(name, "git", &["init", "-q"]);
            place.good(name, "git", &["remote", "add", "origin", &format!("{OWNER}/{name}")]);
            place.good(name, "cargo", &["generate-lockfile"]);
            place.good(name, "git", &["add", "."]);
            place.good(name, "git", &["commit", "-q", "-m", "first"]);
            place.good(".", "git", &["clone", "-q", "--bare", name, &format!("origin/{name}")]);
            place.good(name, "git", &["fetch", "-q"]);
            place.good(name, "formal", &["gen"]);
            place.good(name, "git", &["add", "."]);
            place.good(name, "git", &["commit", "-q", "-m", "generated"]);
            place.good(name, "git", &["push", "-q", "origin", "main"]);
        }
        place
    }

    fn call(&self, folder: &str, program: &str, args: &[&str]) -> Output {
        let program = if program == "formal" { env!("CARGO_BIN_EXE_formal") } else { program };
        let path = format!("{}:{}", self.0.join("bin").display(), std::env::var("PATH").unwrap());
        let mut call = Command::new(program);
        call.current_dir(self.0.join(folder)).args(args).env("PATH", path).env_remove("FORMAL_ROOT");
        call.env("XDG_CACHE_HOME", self.0.join("cache")).env("GIT_CONFIG_GLOBAL", self.0.join("gitconfig"));
        call.env("CARGO_NET_GIT_FETCH_WITH_CLI", "true").output().unwrap()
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
    assert_eq!(said.iter().filter(|output| text(output).contains("waits for a ship in ")).count(), 1);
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
