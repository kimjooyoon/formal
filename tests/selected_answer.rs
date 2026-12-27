use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs};

const TEST: &str = "orders::crowd_orders_8";
const KEY: &str = "orders.w8.owner.net_payout";
const SOURCE: &str = r#"
#[test]
fn gate() { assert!(std::path::Path::new("payout").is_file()); }

mod orders {
    #[test]
    #[ignore = "a measurement"]
    fn crowd_orders_8() {
        use std::io::Write;
        let mut ran = std::fs::OpenOptions::new().append(true).open("ran").unwrap();
        ran.write_all(b"x").unwrap();
        println!("under mode=alone sessions=8");
        for value in std::fs::read_to_string("payout").unwrap().lines() {
            println!("answered orders.w8.owner.net_payout = {value}");
        }
    }
}
"#;

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Workspace {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = env::temp_dir().join(format!("formal-answer-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let workspace = Self(root.canonicalize().unwrap());
        workspace.repo("observer");
        workspace
    }

    fn repo(&self, name: &str) {
        let dir = self.0.join(name);
        for folder in ["src", ".git/objects", ".git/refs/heads"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
        }
        fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let package = format!("name='{name}'\nversion='0.1.0'\n");
        fs::write(dir.join("Cargo.toml"), format!("[package]\n{package}edition='2024'\n[workspace]\n")).unwrap();
        fs::write(dir.join("Cargo.lock"), format!("version = 4\n\n[[package]]\n{package}")).unwrap();
        fs::write(dir.join("src/lib.rs"), SOURCE).unwrap();
        fs::write(dir.join("payout"), "9999").unwrap();
        fs::write(dir.join("ran"), []).unwrap();
    }

    fn verify(&self, args: &[&str], payout: &str, success: bool) -> Value {
        let dir = self.0.join("observer");
        fs::write(dir.join("payout"), payout).unwrap();
        fs::write(dir.join("ran"), []).unwrap();
        let tools = Path::new(env!("CARGO")).parent().unwrap().to_owned();
        let path =
            env::join_paths(std::iter::once(tools).chain(env::split_paths(&env::var_os("PATH").unwrap()))).unwrap();
        let done = Command::new(env!("CARGO_BIN_EXE_formal"))
            .current_dir(&dir)
            .env_clear()
            .env("PATH", path)
            .env("FORMAL_ROOT", &dir)
            .env("HOME", &self.0)
            .env("TMPDIR", &self.0)
            .env("XDG_CACHE_HOME", self.0.join("cache"))
            .env("CARGO_HOME", self.0.join("cargo"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_BUILD_JOBS", "1")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(["verify", "--all"])
            .args(args)
            .output()
            .unwrap();
        let mut value: Value = serde_json::from_slice(&done.stdout).unwrap_or_else(|_| panic!("{done:?}"));
        assert_eq!(done.status.success(), success, "{args:?} {value}");
        if !success {
            assert!(value["error"].is_string());
            return value;
        }
        assert_eq!(fs::read(dir.join("ran")).unwrap(), b"x");
        for field in ["checks", "measurements"] {
            for row in value[field].as_array_mut().unwrap() {
                assert!(row.as_object_mut().unwrap().remove("ms").unwrap().is_u64());
            }
        }
        value
    }
}

#[test]
fn selected_decimal_comes_from_one_execution_and_leaves_ordinary_verification_intact() {
    let workspace = Workspace::new();
    let baseline = workspace.verify(&[], "7768", true);
    let job = &baseline["measurements"][0];
    assert_eq!(
        baseline,
        json!({
            "scope":"all","checks":[{"repo":"observer","passed":1,"ignored":1}],
            "measurements":[{
                "repo":"observer","passed":1,"answers":1,"exact":[TEST],"measured":[],
                "commit":job["commit"],"lock":job["lock"],
                "argv":["cargo","test","--locked","--workspace","--all-targets","--","--format","pretty",
                        "--color","never","--ignored","--exact","--nocapture","--test-threads=1",TEST]
            }]
        })
    );
    let select = ["--answer-u64", "observer", TEST, KEY];
    for payout in ["7768", "8739"] {
        let mut report = workspace.verify(&select, payout, true);
        let selected = report["measurements"][0].as_object_mut().unwrap().remove("answer_u64").unwrap();
        assert_eq!(
            selected,
            json!({"test":TEST,"key":KEY,"status":"ok","decimal":payout,"under":{"mode":"alone","sessions":"8"}})
        );
        assert_eq!(report, baseline);
    }
    for (key, input, status) in
        [("orders.w8.unknown", "7768", "missing"), (KEY, "7768\n8739", "ambiguous"), (KEY, "7.768", "not_u64")]
    {
        let report = workspace.verify(&["--answer-u64", "observer", TEST, key], input, true);
        assert_eq!(report["measurements"][0]["answer_u64"], json!({"test":TEST,"key":key,"status":status}));
    }
    for (repo, test) in [("absent", TEST), ("observer", "orders::absent")] {
        workspace.verify(&["--answer-u64", repo, test, KEY], "7768", false);
    }
    workspace.repo("peer");
    let both = workspace.verify(&["--answer-u64", "observer", TEST, KEY, "peer"], "8739", true);
    let jobs = both["measurements"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["repo"], "observer");
    assert_eq!(jobs[0]["answer_u64"]["decimal"], "8739");
    assert_eq!(jobs[1]["repo"], "peer");
    assert!(jobs[1].get("answer_u64").is_none());
    assert_eq!(fs::read(workspace.0.join("peer/ran")).unwrap(), b"x");
}
