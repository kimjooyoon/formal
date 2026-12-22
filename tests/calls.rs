use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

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
        let runs = r#"[{"id":1,"workflow":"check","status":"completed","conclusion":"success","seconds":7}]"#;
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

    fn call(&self, args: &[&str]) -> (bool, String) {
        let path = format!("{}:{}", self.0.display(), std::env::var("PATH").unwrap());
        let mut call = Command::new(env!("CARGO_BIN_EXE_formal"));
        call.current_dir(self.here()).env("PATH", path).env("XDG_CACHE_HOME", self.0.join("cache"));
        let done = call.env_remove("FORMAL_ROOT").args(args).output().unwrap();
        (done.status.success(), String::from_utf8_lossy(&done.stdout).trim().to_string())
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
fn weaken_says_at_once_what_it_cant_use() {
    let place = Place::new("weaken");
    let said = |text: &str| place.call(&["weaken", &place.attacks(text)]);
    let (done, stale) = said(&format!("{STALE}attack src/gone.rs: gone\n- a\n+ b\n"));
    assert!(
        !done && stale.contains("stale: src/lib.rs doesn't have") && stale.contains("gone: src/gone.rs: "),
        "{stale}"
    );
    let (done, none) = said("atack src/lib.rs: x\n- a < 2\n+ a < 3\n");
    assert!(!done && none.contains("attacks.txt: no line `attack FILE: NAME`"), "{none}");
    assert!(place.call(&["weaken", "nowhere"]).1.starts_with("error: nowhere: "));
    assert_eq!(place.call(&["weaken"]), (true, "ok: no changed code to weaken".into()));
    assert!(!place.here().join("target/weaken").exists(), "nothing was copied or built");
}

#[test]
fn a_mistake_that_no_test_notices_is_no_failed_call() {
    let place = Place::new("verdict");
    let (done, said) = place.call(&["weaken", &place.attacks("attack src/lib.rs: most\n- a < 2\n+ a < 3\n")]);
    assert_eq!((done, said.as_str()), (false, "error: 1 of 1\nmost: NOT noticed"));
    assert!(place.call(&["weaken"]).0);
    let tools = place.call(&["tools"]).1;
    assert!(tools.lines().any(|line| line.starts_with("weaken: 2 times") && line.ends_with(" 0 failed")), "{tools}");
}

#[test]
fn what_is_committed_but_not_published_is_tested() {
    let place = Place::new("local");
    let origin = place.0.join("origin/here");
    let bare = Command::new("git").args(["clone", "-q", "--bare"]).arg(place.here()).arg(&origin).status().unwrap();
    assert!(bare.success());
    place.git(&["remote", "set-url", "origin", &origin.display().to_string()]);
    assert_eq!(place.call(&["local"]), (true, "ok: nothing unpublished".into()));
    let code = |least: u8| {
        let text = format!(
            "pub fn less(a: u8) -> bool {{\n    a < {least}\n}}\n\n#[test]\nfn one() {{\n    assert!(less(1));\n}}\n"
        );
        fs::write(place.here().join("src/lib.rs"), text).unwrap();
        place.commit();
    };
    code(1);
    let (done, said) = place.call(&["local"]);
    assert!(!done && said.contains("test one ... FAILED"), "{said}");
    code(3);
    let (done, said) = place.call(&["local"]);
    assert!(done && said.starts_with("here ok: "), "{said}");
    place.git(&["push", "-q", "origin", "main"]);
    assert_eq!(place.call(&["local"]), (true, "ok: nothing unpublished".into()));
    place.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
    assert!(place.call(&["local"]).1.starts_with("here ok"), "nothing is known to be published");
}

fn has_linux() -> bool {
    let args = ["--print", "target-libdir", "--target", "x86_64-unknown-linux-gnu"];
    let said = Command::new("rustc").args(args).output().unwrap();
    !cfg!(target_os = "linux") && PathBuf::from(String::from_utf8(said.stdout).unwrap().trim()).is_dir()
}

const LINUX_ONLY: &str = "\n#[cfg(all(test, target_os = \"linux\"))]\nfn two() {\n    libc::getpid();\n}\n";

#[test]
fn what_only_linux_compiles_is_checked() {
    let place = Place::new("linux");
    let (done, said) = place.call(&["test"]);
    assert!(done && said.contains("linux check ") == has_linux(), "{said}");
    if cfg!(target_os = "linux") {
        return;
    }
    let code = fs::read_to_string(place.here().join("src/lib.rs")).unwrap();
    fs::write(place.here().join("src/lib.rs"), code + LINUX_ONLY).unwrap();
    let (done, said) = place.call(&["test"]);
    assert_eq!(done, !has_linux(), "{said}");
    let errors = said.lines().filter(|line| line.starts_with("error")).count();
    assert!(done || said.starts_with("error: linux: error[E0433]") && errors == 1, "{said}");
}

#[test]
fn ci_waits_once_for_each_pushed_commit() {
    let place = Place::new("ci");
    let first = place.call(&["ci"]);
    assert!(first.0 && first.1.ends_with("CI 7 s"), "{}", first.1);
    let asked = place.asked();
    let kept =
        |file: &str| String::from_utf8_lossy(&fs::read(place.0.join("cache/formal").join(file)).unwrap()).into_owned();
    assert!(kept("times").contains("run here"));
    assert_eq!(kept("builds"), format!("{}\n", place.here().canonicalize().unwrap().display()));
    assert_eq!((place.call(&["ci"]), place.asked()), (first, asked), "what passed is known");
    place.commit();
    let (done, said) = place.call(&["ci"]);
    assert!(!done && said.starts_with("error: here: ") && said.ends_with(" isn't pushed"), "{said}");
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
        for part in said.trim_start_matches("ok: ").split(", ") {
            let words: Vec<&str> = part.split(' ').collect();
            let end = words.iter().position(|word| *word == "s").unwrap();
            println!("measured test.{name}.{} {} s", words[..end - 1].join("-"), words[end - 1]);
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

#[test]
#[ignore = "a measurement"]
fn help_calls() {
    let place = Place::new("help");
    let names = place.call(&["help"]).1;
    let names =
        names.lines().filter_map(|line| line.strip_prefix("to ")?.split_once(": ")).flat_map(|(_, n)| n.split(' '));
    let bytes: usize = names.map(|name| place.call(&["help", name]).1.len()).sum();
    println!("measured help.bytes {bytes} bytes");
}
