use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{env, fs, process::Command};

const FORMAL: &str = env!("CARGO_BIN_EXE_formal");
const BUILD: [&str; 5] =
    ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"];
const SHOW: &str = "std::env::current_exe().unwrap().canonicalize().unwrap().display()";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = env::temp_dir().join(format!("formal fast {name} {}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let fixture = Fixture(root.canonicalize().unwrap());
        fixture.write("Cargo.toml", "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2024\"\n");
        fixture.write(".cargo/config.toml", "[alias]\nmarket = \"run --quiet --release --package fixture --\"\n");
        fixture
    }

    // A profile of its own, and a program that is named otherwise than its package.
    fn profiled(name: &str, profile: &str) -> Fixture {
        let fixture = Fixture::new(name);
        let manifest = "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2024\"\n[[bin]]\nname=\"other\"\npath=\"src/main.rs\"\n[profile.agent]\ninherits=\"release\"\n";
        fixture.write("Cargo.toml", manifest);
        let alias = format!("[alias]\nmarket = \"run --quiet --profile {profile} --package fixture --\"\n");
        fixture.write(".cargo/config.toml", &alias);
        fixture
    }

    // How often a call of the alias starts Cargo, its own start included.
    fn cargo_calls(&self, exe: &Path) -> usize {
        let calls = self.0.join("calls");
        _ = fs::remove_file(&calls);
        let real = env::var("CARGO").unwrap();
        self.write("bin/cargo", &format!("#!/bin/sh\necho >> '{}'\nexec '{real}' \"$@\"\n", calls.display()));
        said(Command::new("chmod").arg("755").arg(self.0.join("bin/cargo")));
        let path = format!("{}:{}", self.0.join("bin").display(), env::var("PATH").unwrap());
        said(self.command(exe, "A").env("PATH", path));
        fs::read_to_string(&calls).map_or(0, |calls| calls.lines().count())
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn source(&self, expr: &str) {
        self.write("src/main.rs", &format!("fn main(){{println!(\"{{}} {{}}\",{expr},{SHOW});}}"));
    }

    fn command(&self, exe: &Path, version: &str) -> Command {
        let mut cmd = Command::new(exe);
        BUILD.iter().for_each(|key| _ = cmd.env_remove(key));
        cmd.current_dir(&self.0).env("XDG_CACHE_HOME", self.0.join("cache")).env("FIXTURE_VERSION", version);
        cmd.arg("market");
        cmd
    }

    fn check(&self, custom: bool, version: &str) -> String {
        let run = |exe: &str| {
            let mut cmd = self.command(Path::new(exe), version);
            if custom {
                cmd.env("CARGO_TARGET_DIR", self.0.join("other target"));
            }
            said(&mut cmd)
        };
        let got = run(FORMAL);
        assert_eq!(got, run("cargo"));
        got
    }
}

fn said(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn aliases_respect_build_inputs_and_target_overrides() {
    let fixture = Fixture::new("inputs");
    let stamp = fixture.0.join("target/release/fixture.fast");
    let check = |custom, version: &str| fixture.check(custom, version);
    fixture.source("123");
    check(true, "A");
    assert!(!stamp.exists());
    check(false, "A");
    check(false, "A");
    let before = fs::read(&stamp).unwrap();
    assert!(check(true, "A").contains("other target"));
    assert_eq!(fs::read(&stamp).unwrap(), before);
    check(false, "A");
    for expr in [r#"env!("FIXTURE_VERSION")"#, r#"option_env! ("FIXTURE_VERSION").unwrap()"#] {
        fixture.source(expr);
        for version in ["secret-A", "secret-B"] {
            assert!(check(false, version).starts_with(version));
            assert!(check(true, version).starts_with(version));
            assert_eq!(fs::read(&stamp).unwrap(), before);
        }
    }
}

#[test]
fn members_and_included_files_are_build_inputs() {
    let fixture = Fixture::new("members");
    let root = "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2024\"\n[workspace]\nmembers=[\"member\"]\n[dependencies]\nmember={path=\"member\"}\n";
    let member =
        |rest: &str| format!("[package]\nname=\"member\"\nversion=\"0.1.0\"\nedition=\"2024\"\n{rest}[features]\n");
    fixture.write("Cargo.toml", root);
    fixture.write("member/Cargo.toml", &(member("") + "default=[]\nmore=[]\n"));
    fixture.write("member/src/lib.rs", "pub const VALUE: &str = include!(\"value.inc\");");
    fixture.write("member/src/value.inc", "if cfg!(feature = \"more\") { \"more\" } else { \"less\" }");
    fixture.source("member::VALUE");
    let is = |version: &str, wanted: &str| {
        let got = fixture.check(false, version);
        assert!(got.starts_with(wanted), "{got}");
    };
    is("A", "less");
    is("A", "less");
    fixture.write("member/Cargo.toml", &(member("") + "default=[\"more\"]\nmore=[]\n"));
    is("A", "more");
    fixture.write("member/src/value.inc", "\"other\"");
    is("A", "other");
    fixture.write("member/src/value.inc", "env!(\"FIXTURE_VERSION\")");
    is("A", "A");
    is("B", "B");
    let script = "fn main() {\n    println!(\"cargo::rerun-if-env-changed=FIXTURE_VERSION\");\n    println!(\"cargo::rustc-env=MADE={}\", std::env::var(\"FIXTURE_VERSION\").unwrap());\n    if std::env::var(\"FIXTURE_VERSION\").unwrap() == \"C\" {\n        println!(\"cargo::rustc-cfg=c\");\n    }\n}\n";
    fixture.write("member/src/value.inc", "if cfg!(c) { \"yes\" } else { \"no\" }");
    for (file, build) in [("build.rs", ""), ("made.rs", "build = \"made.rs\"\n")] {
        fixture.write(&format!("member/{file}"), script);
        fixture.write("member/Cargo.toml", &member(build));
        is("C", "yes");
        is("D", "no");
        is("C", "yes");
        fs::remove_file(fixture.0.join("member").join(file)).unwrap();
    }
}

#[test]
fn aliases_with_a_profile_start_the_built_program_without_cargo() {
    for (profile, folder) in [("agent", "agent"), ("dev", "debug"), ("release", "release")] {
        let fixture = Fixture::profiled(&format!("profile {profile}"), profile);
        let stamp = fixture.0.join("target").join(folder).join("fixture.fast");
        // The first build writes Cargo.lock, so only what comes after it is kept.
        fixture.source("0");
        fixture.check(false, "A");
        for expr in ["123", "456"] {
            fixture.source(expr);
            let got = fixture.check(false, "A");
            assert!(got.starts_with(expr) && got.trim().ends_with(&format!("target/{folder}/other")), "{got}");
            assert!(fs::read_to_string(&stamp).unwrap().starts_with("other\n"));
            assert_eq!(fixture.cargo_calls(Path::new(FORMAL)), 0, "{profile}");
        }
        assert!(fixture.check(true, "A").contains("other target"));
    }
}

const BEFORE: &str = "bffa049";
const ROUNDS: usize = 21;

// The program as it was before its cache was checked against the build's inputs.
fn before() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let folder = here.join("target/before");
    let git = |args: &[&str]| said(Command::new("git").current_dir(here).args(args));
    if !folder.exists() {
        git(&["clone", "-q", "--shared", "--no-checkout", ".", "target/before"]);
    }
    git(&["-C", "target/before", "checkout", "-q", "--force", BEFORE]);
    let mut build = Command::new("cargo");
    BUILD.iter().for_each(|key| _ = build.env_remove(key));
    said(build.current_dir(&folder).args(["build", "--quiet", "--release", "--bin", "formal"]));
    folder.join("target/release/formal")
}

#[test]
#[ignore = "a measurement"]
fn alias_calls() {
    let before = before();
    measured(&before, "alias", |name| Fixture::new(&format!("speed {name}")));
    measured(&before, "alias.profile", |name| Fixture::profiled(&format!("speed profile {name}"), "agent"));
}

fn measured(before: &Path, kind: &str, fixture: impl Fn(&str) -> Fixture) {
    let programs = [("before", before), ("now", Path::new(FORMAL)), ("cargo", Path::new("cargo"))];
    // A folder for each: they don't keep what they know in the same way.
    let fixtures = programs.map(|(name, _)| fixture(name));
    fixtures.iter().for_each(|fixture| fixture.source("123"));
    let mut times = [const { Vec::new() }; 3];
    for round in 0..=ROUNDS {
        for step in 0..programs.len() {
            let at = if round % 2 == 0 { step } else { programs.len() - 1 - step };
            let mut command = fixtures[at].command(programs[at].1, "A");
            let start = Instant::now();
            said(&mut command);
            if round > 0 {
                times[at].push(start.elapsed().as_micros());
            }
        }
    }
    for (((name, program), mut times), at) in programs.into_iter().zip(times).zip(&fixtures) {
        times.sort_unstable();
        println!("measured {kind}.{name}.median {} us", times[ROUNDS / 2]);
        println!("measured {kind}.{name}.p95 {} us", times[(ROUNDS * 95).div_ceil(100) - 1]);
        if name != "cargo" {
            println!("measured {kind}.{name}.cargo {} calls", at.cargo_calls(program));
        }
    }
}
