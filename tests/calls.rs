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
}

fn measured(name: &str, work: impl Fn()) {
    let start = Instant::now();
    work();
    println!("measured {name} {} ms", start.elapsed().as_millis());
}

const STALE: &str = "attack src/lib.rs: stale\n- a < 3\n+ a < 4\n";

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
