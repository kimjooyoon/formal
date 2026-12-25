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

// GitHub, for the branches work/x: a run for the commit that such a branch has, which in its first attempt has met
// another commit of `low`.
const GITHUB: &str = r#"#!/bin/sh
here=$(dirname "$(dirname "$0")")
for word; do case "$word" in repos/*) path=$word ;; esac; done
[ -n "$path" ] || exit 1
name=$(echo "$path" | cut -d/ -f3)
attempt=$(cat "$here/attempt-$name" 2> /dev/null || echo 1)
end=$(cat "$here/end-$name" 2> /dev/null || echo success)
head=$(git -C "$here/origin/$name" rev-parse -q --verify refs/heads/work/x)
case "$path" in
*/actions/caches\?*) echo 5 ;;
*/actions/caches/*) echo "$name ${path##*/}" >> "$here/forgotten" ;;
*/actions/runs\?*)
  [ -e "$here/none" ] && { echo '[]'; exit; }
  [ "${path##*head_sha=}" = "$head" ] || { echo '[]'; exit; }
  echo "[{\"id\":1,\"run_attempt\":$attempt,\"path\":\"check.yml\",\"status\":\"$(cat "$here/status" 2> /dev/null || echo completed)\",\"conclusion\":\"$end\",\"html_url\":\"https://x/$name\",\"head_sha\":\"$head\",\"head_branch\":\"work/x\"}]" ;;
*/rerun) echo $((attempt + 1)) > "$here/attempt-$name" ;;
*/jobs\?*) echo "[{\"id\":7,\"name\":\"check\",\"conclusion\":\"$end\",\"seconds\":9}]" ;;
*/annotations)
  low=$([ "$attempt" = 1 ] || [ -e "$here/other" ] && echo 01d || git -C "$here/origin/low" rev-parse refs/heads/work/x)
  echo "$head checks e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 $([ "$name" = up ] && echo "low:$low")" ;;
*/logs)
  case "$*" in *--allow-escape-sequences*) ;; *) echo "the response contains terminal escape sequences" >&2; exit 1 ;; esac
  printf 'all is well\nerror: it broke\n##[error]Process completed with exit code 1.\nmore\n' ;;
esac
"#;

#[test]
fn what_the_ci_has_judged_is_shipped_without_a_test_here() {
    let place = Place::new("work");
    fs::write(place.0.join("bin/gh"), GITHUB).unwrap();
    let trees = ["low", "up"].map(|name| {
        write(
            &place.0.join(name).join(".github/workflows/check.yml"),
            "on:\n  push:\n    branches: [main, 'work/**']\n",
        );
        write(&place.0.join(name).join("spec/antt/src/Lib.antt"), "--@doc AGENTS.md 10\n-- Read this.\n");
        place.good(name, "formal", &["gen"]);
        for args in [&["add", "."][..], &["commit", "-q", "-m", "workflow"], &["push", "-q", "origin", "main"]] {
            place.good(name, "git", args);
        }
        place.good(name, "git", &["worktree", "add", "-q", "-b", "work/x", ".worktrees/x"]);
        format!("{name}/.worktrees/x")
    });
    let [low, up] = &trees;
    let commit = |tree: &str, file: &str, text: &str| {
        write(&place.0.join(tree).join(file), text);
        place.good(tree, "git", &["add", "."]);
        place.good(tree, "git", &["commit", "-q", "-m", "a change"]);
    };
    let hand_with = |more: &[&str]| {
        let said = place
            .command(low, "formal", &[&["ci", "--work"], more].concat())
            .env("FORMAL_POLL_MS", "1")
            .output()
            .unwrap();
        let answer: serde_json::Value =
            serde_json::from_slice(&said.stdout).unwrap_or_else(|_| panic!("{}", text(&said)));
        (said.status.success(), answer)
    };
    let hand = || hand_with(&[]);
    let of = |name: &str| place.good(&format!("{name}/.worktrees/x"), "git", &["rev-parse", "HEAD"]);

    write(&place.0.join(low).join("src/lib.rs"), "pub fn cost() -> u32 {\n    2\n}\n");
    let (is_fine, said) = hand();
    assert!(!is_fine && said["error"].as_str().unwrap().contains("uncommitted: src/lib.rs"), "{said}");
    commit(low, "src/lib.rs", "pub fn cost() -> u32 {\n    2\n}\n");
    commit(up, "src/lib.rs", "#[test]\nfn cost() {\n    assert!(low::cost() > 1);\n}\n");

    let (is_fine, said) = hand();
    assert!(is_fine && said["passed"] == true, "{said}");
    assert_eq!(said["repos"][0]["commit"], of("low"));
    assert_eq!(said["repos"][1]["with"], serde_json::json!({"low": of("low")}));
    assert_eq!(fs::read_to_string(place.0.join("attempt-up")).unwrap().trim(), "2", "it ran again with this `low`");
    assert!(!place.0.join("attempt-low").exists());

    write(&place.0.join("end-up"), "failure");
    let (is_fine, said) = hand();
    assert!(!is_fine && said["repos"][0]["passed"] == true && said["repos"][1]["passed"] == false, "{said}");
    assert_eq!(said["repos"][1]["jobs"][0]["why"], serde_json::json!(["error: it broke"]));

    fs::remove_file(place.0.join("end-up")).unwrap();
    for (file, text, why) in [
        ("none", "", "no run has started"),
        ("status", "in_progress", "not over"),
        ("other", "", "judged with other commits of its neighbours, or cancelled"),
    ] {
        write(&place.0.join(file), text);
        let (is_fine, said) = hand();
        fs::remove_file(place.0.join(file)).unwrap();
        assert!(!is_fine && said["repos"][1]["passed"] == false && said["repos"][1]["error"] == why, "{why}: {said}");
    }
    write(&place.0.join("attempt-up"), "2");

    let (is_fine, said) = hand_with(&["--weaken"]);
    let mark = said["repos"][0]["commit"].as_str().unwrap();
    assert!(is_fine && said["repos"][1]["with"]["low"] == mark, "{said}");
    let shown = place.good(low, "git", &["log", "-1", "--format=%P %s", mark]);
    assert_eq!(shown, format!("{} [weaken]", of("low")));
    assert_eq!(place.good(low, "git", &["diff", "HEAD", mark]), "");
    assert!(hand().0);

    write(&place.0.join("end-up"), "failure");
    let other = place.0.join(up).display().to_string();
    let ship = || place.call(low, "formal", &["ship", "--ci", "judged", &other]);
    let refused = |why: &str| {
        let said = ship();
        assert!(!said.status.success() && text(&said).contains(why), "{why}: {}", text(&said));
        for tree in &trees {
            assert_eq!(place.good(tree, "git", &["status", "--short", "Cargo.lock", "AGENTS.md"]), "");
        }
    };
    refused("https://x/up completed failure");
    fs::remove_file(place.0.join("end-up")).unwrap();
    fs::remove_file(place.0.join("attempt-up")).unwrap();
    refused("ran with {\"low\":\"01d\"}");
    write(&place.0.join("attempt-up"), "2");
    write(&place.0.join(up).join("more.txt"), "more");
    refused("not as committed: more.txt");
    commit(up, "more.txt", "more");
    refused("0 of 1 workflows have a run");
    commit(up, "AGENTS.md", "By hand.\n");
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);
    refused("not as committed: AGENTS.md");
    place.good(up, "git", &["reset", "-q", "--hard", "HEAD~1"]);
    commit(up, ".github/workflows/check.yml", "on:\n  push:\n    branches: ['work/**']\n");
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);
    refused("its workflows aren't those of origin/main");
    place.good(up, "git", &["reset", "-q", "--hard", "HEAD~1"]);
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);

    let said = ship();
    assert!(said.status.success(), "{}", text(&said));
    for (name, tree) in ["low", "up"].into_iter().zip(&trees) {
        let made = Command::new("find").arg(place.0.join(tree).join("target")).output().unwrap();
        assert!(!place.0.join(tree).join("target/debug").exists(), "{name} was tested here: {}", text(&made));
        assert_eq!(place.good(name, "git", &["ls-remote", "origin", "main"]).split('\t').next().unwrap(), of(name));
    }
    assert!(place.good(up, "git", &["show", "HEAD:Cargo.lock"]).contains(&of("low")));

    let branch = |name: &str| place.good(name, "git", &["ls-remote", "origin", "refs/heads/work/x"]);
    assert!(!branch("up").is_empty() && !branch("up").starts_with(&of("up")), "the ship has moved the lock");
    assert!(place.good("up", "formal", &["worktree", "remove", "x"]).ends_with("deleted work/x on origin"));
    assert_eq!(branch("up"), "");
    let there = place.good("low", "git", &["commit-tree", "-m", "of others", "HEAD^{tree}"]);
    place.good("low", "git", &["push", "-q", "-f", "origin", &format!("{there}:refs/heads/work/x")]);
    let said = place.good("low", "formal", &["worktree", "remove", "x"]);
    assert!(said.contains("kept work/x on origin") && !branch("low").is_empty(), "{said}");
    assert_eq!(fs::read_to_string(place.0.join("forgotten")).unwrap(), "up 5\n", "only the caches of a deleted branch");
}
