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

// What formal says is one JSON value.
fn fault(said: &Output) -> serde_json::Value {
    serde_json::from_slice(&said.stdout).unwrap_or_else(|_| panic!("{}", text(said)))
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
    for local in &said[..2] {
        assert_eq!(fault(local)["ok"], true, "{}", text(local));
    }
    assert_eq!(seen, 0);
    assert_eq!(fault(&place.call("up", "formal", &["local", "check"]))["ok"], true);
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
        let conflict = serde_json::json!({"error":"conflict","changed":[file],"folder":up});
        assert!(!said.status.success() && fault(&said) == conflict, "{}", text(&said));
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
        let said = place.good("low", "formal", &[tool]);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&said).unwrap()["ok"], true, "{tool}: {said}");
    }
    fs::write(&broken, "").unwrap();
    for tool in tools {
        assert_eq!(
            place.good("low", "formal", &[tool]),
            r#"{"ok":true}"#,
            "{tool} knows here that this code has passed"
        );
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
            "#!/bin/sh\ncase \"$*\" in\n\"run list --commit {commit} --workflow tool.yml \"*) echo '[{{\"databaseId\":7}}]' ;;\n\"run list \"*) echo '[]' ;;\n\"run view 7 --log\"*) printf 'publish\\tbuild\\t2026Z %s  formal-%s-Linux-X64\\n' {sum} {commit} ;;\nesac\n"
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
    assert_eq!(shipped("four"), with_sum(&second), "a known sum stays when nobody can say it any more");

    built(&second);
    write(&place.0.join("up/.github/workflows/check.yml"), &with_sum(&second).replace(&sum, &"6".repeat(64)));
    assert_eq!(shipped("five"), with_sum(&second), "the sum of another tool is put right");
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
    let said = fault(&refused);
    assert!(!refused.status.success() && text(&refused).contains("AGENTS.md is out of date"), "{said}");
    assert_eq!(said["refused_by"], newer, "the formal that Cargo.lock names from now on refuses this: {said}");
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

// GitHub, for the branches work/x: a run of check.yml for the commit that such a branch has, which in its first attempt
// has met another commit of `low`, and one of lean.yml for the commit in lean-NAME, which says nothing about neighbours.
// On main of formal are the commits in `published`.
const GITHUB: &str = r#"#!/bin/sh
here=$(dirname "$(dirname "$0")")
for word; do case "$word" in repos/*) path=$word ;; esac; done
[ -n "$path" ] || exit 1
name=$(echo "$path" | cut -d/ -f3)
attempt=$(cat "$here/attempt-$name" 2> /dev/null || echo 1)
end=$(cat "$here/end-$name" 2> /dev/null || echo success)
end_lean=$(cat "$here/end-lean" 2> /dev/null || echo success)
lean=$(cat "$here/lean-$name" 2> /dev/null)
head=$(git -C "$here/origin/$name" rev-parse -q --verify refs/heads/work/x)
row() {
  conclusion=null
  [ "$4" != completed ] || conclusion="\"$5\""
  echo "{\"id\":$1,\"run_attempt\":$2,\"path\":\".github/workflows/$3\",\"status\":\"$4\",\"conclusion\":$conclusion,\"html_url\":\"https://x/$name\",\"head_sha\":\"$6\",\"head_branch\":\"work/x\"}"
}
job() {
  printf '{"jobs":[{"id":%s,"name":"%s","conclusion":"%s","started_at":"2026-01-01T00:00:00Z","completed_at":"2026-01-01T00:00:09Z"}]}\n' "$1" "$2" "$3"
}
case "$path" in
*/actions/caches\?*) echo '{"actions_caches":[{"id":5}]}' ;;
*/actions/caches/*) echo "$name ${path##*/}" >> "$here/forgotten" ;;
*/actions/runs\?*)
  [ -e "$here/none" ] && { echo '{"workflow_runs":[]}'; exit; }
  [ "$name" = up ] && [ -e "$here/meanwhile" ] && { echo '// meanwhile' >> "$(cat "$here/meanwhile")"; rm "$here/meanwhile"; }
  [ "${path##*head_sha=}" = "$head" ] || { echo '{"workflow_runs":[]}'; exit; }
  status=$(cat "$here/status" 2> /dev/null || echo completed)
  if [ -e "$here/slow" ]; then
    echo >> "$here/asked-$name"
    [ "$(wc -l < "$here/asked-$name")" -gt 15 ] || status=in_progress
    # Cancelled by a later push, and its successor isn't there yet.
    [ "$name $(wc -l < "$here/asked-$name" | tr -d ' ')" != "up 1" ] || { status=completed; end=cancelled; }
    # A run that is asked to run again stands there as before for a while.
    [ ! -e "$here/rerun-$name" ] || { echo >> "$here/rerun-$name"; [ "$(wc -l < "$here/rerun-$name")" -le 4 ] || { attempt=2; echo 2 > "$here/attempt-$name"; }; }
  fi
  row 1 $attempt check.yml "$status" "$end" "$head" > "$here/rows-$name"
  [ "$lean" != "$head" ] || row 2 1 lean.yml completed "$end_lean" "$lean" >> "$here/rows-$name"
  printf '{"workflow_runs":[%s]}\n' "$(paste -s -d , "$here/rows-$name")" ;;
*/workflows/lean.yml/runs\?*)
  [ -n "$lean" ] && printf '{"workflow_runs":[%s]}\n' "$(row 2 1 lean.yml completed "$end_lean" "$lean")" || echo '{"workflow_runs":[]}' ;;
*/compare/*)
  pin=${path##*/}
  grep -qx "${pin%...main}" "$here/published" 2> /dev/null && echo '{"status":"ahead"}' || echo '{"status":"diverged"}' ;;
*/rerun)
  echo "$name $(cat "$here/asked-$name" 2> /dev/null | wc -l | tr -d ' ')" >> "$here/reruns"
  if [ -e "$here/slow" ]; then echo >> "$here/rerun-$name"; else echo $((attempt + 1)) > "$here/attempt-$name"; fi ;;
*/runs/2/jobs\?*) job 8 proofs "$end_lean" ;;
*/check-runs/8/*) echo '[]' ;;
*/jobs\?*) job 7 check "$end" ;;
*/annotations)
  low=$(git -C "$here/origin/low" rev-parse -q --verify refs/heads/work/x)
  [ -z "$low" ] || { [ "$attempt" != 1 ] && [ ! -e "$here/other" ]; } || low=01d
  packages=$(cat "$here/packages" 2> /dev/null || echo e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855)
  printf '[{"title":"tested","message":"%s checks %s %s"}]\n' "$head" "$packages" "$([ "$name" = up ] && echo "${low:+low:$low}")" ;;
*/logs)
  case "$*" in *--allow-escape-sequences*) ;; *) echo "the response contains terminal escape sequences" >&2; exit 1 ;; esac
  printf 'all is well\nerror: it broke\n##[error]Process completed with exit code 1.\nmore\n' ;;
esac
"#;

const CHECK: &str = "on:\n  push:\n    branches: [main, 'work/**']\n";

impl Place {
    // Both get these workflows on main and then a worktree work/x.
    fn branches(&self, workflows: &[(&str, &str)]) -> [String; 2] {
        fs::write(self.0.join("bin/gh"), GITHUB).unwrap();
        ["low", "up"].map(|name| {
            for (file, text) in workflows {
                write(&self.0.join(name).join(".github/workflows").join(file), text);
            }
            write(&self.0.join(name).join("spec/antt/src/Lib.antt"), "--@doc AGENTS.md 10\n-- Read this.\n");
            self.good(name, "formal", &["gen"]);
            self.commit(name, "", "");
            self.good(name, "git", &["push", "-q", "origin", "main"]);
            self.good(name, "git", &["worktree", "add", "-q", "-b", "work/x", ".worktrees/x"]);
            format!("{name}/.worktrees/x")
        })
    }

    fn commit(&self, tree: &str, file: &str, text: &str) -> String {
        if !file.is_empty() {
            write(&self.0.join(tree).join(file), text);
        }
        self.good(tree, "git", &["add", "."]);
        self.good(tree, "git", &["commit", "-q", "-m", "a change"]);
        self.good(tree, "git", &["rev-parse", "HEAD"])
    }

    fn hand(&self, tree: &str, more: &[&str]) -> (bool, serde_json::Value) {
        let mut call = self.command(tree, "formal", &[&["ci", "--work"], more].concat());
        let said = call.env("FORMAL_POLL_MS", "1").output().unwrap();
        let answer = serde_json::from_slice(&said.stdout).unwrap_or_else(|_| panic!("{}", text(&said)));
        (said.status.success(), answer)
    }

    fn on_origin(&self, name: &str) -> String {
        let said = self.good(name, "git", &["ls-remote", "origin", "refs/heads/work/x"]);
        said.split('\t').next().unwrap().to_string()
    }
}

// Twelve polls are enough to see that a run is missing, not that it is over. A cancelled run may still get a successor,
// and a run that is asked to run again is not over at once.
#[test]
fn a_run_is_waited_for_as_long_as_it_takes() {
    let place = Place::new("slow");
    let [low, up] = &place.branches(&[("check.yml", CHECK)]);
    place.commit(low, "more.txt", "more");
    place.commit(up, "more.txt", "more");
    write(&place.0.join("slow"), "");
    let said = place.command(up, "formal", &["ci", "--work"]).env("FORMAL_POLL_MS", "100").output().unwrap();
    assert!(said.status.success(), "{}", text(&said));
    let reruns = fs::read_to_string(place.0.join("reruns")).unwrap();
    assert_eq!(reruns, "up 16\n", "once, when the run has ended at last: {}", text(&said));
}

#[test]
fn only_a_published_action_is_a_judge() {
    let place = Place::new("hollow");
    let check = |pin: &str| format!("{CHECK}jobs:\n  check:\n    steps:\n      - uses: kimjooyoon/formal@{pin}\n");
    let [known, hollow] = ["a", "b"].map(|digit| digit.repeat(40));
    write(&place.0.join("published"), &format!("{known}\n"));
    let [_, up] = &place.branches(&[("check.yml", &check(&known))]);
    place.commit(up, "more.txt", "more");
    for pin in [hollow.as_str(), "main"] {
        place.commit(up, ".github/workflows/check.yml", &check(pin));
        assert!(place.hand(up, &[]).0);
        let said = place.call(up, "formal", &["ship", "--ci", "judged"]);
        let said = (said.status.success(), fault(&said));
        assert!(!said.0 && said.1["error"] == "unpublished_action", "{}", said.1);
        assert_eq!(said.1["action"], format!("kimjooyoon/formal@{pin}"));
        place.good(up, "git", &["reset", "-q", "--hard", "HEAD~1"]);
    }
    assert!(place.hand(up, &[]).0);
    place.good(up, "formal", &["ship", "--ci", "judged"]);
    assert!(!place.0.join(up).join("target/debug").exists(), "one repository that the CI has judged isn't tested here");
}

#[test]
fn a_workflow_for_some_files_counts_where_they_change() {
    let place = Place::new("some");
    let lean = "on:\n  push:\n    branches: [main, 'work/**']\n    paths: &paths\n      - 'lean/**'\n  pull_request:\n    paths: *paths\n";
    let [low, up] = &place.branches(&[("check.yml", CHECK), ("lean.yml", lean)]);
    let ship = |with: &[&str]| place.call(up, "formal", &[&["ship", "--ci", "judged"], with].concat());
    let refused = |with: &[&str], why: &str| {
        let said = ship(with);
        assert!(!said.status.success() && fault(&said)["error"] == why, "{why}: {}", text(&said));
        fault(&said)
    };
    place.commit(up, "more.txt", "more");
    let (is_fine, said) = place.hand(up, &[]);
    assert!(is_fine, "none of its files has changed: {said}");

    let proven = place.commit(up, "lean/a", "a proof");
    let (is_fine, said) = place.hand(up, &[]);
    let lean = ".github/workflows/lean.yml";
    let one = &said["repos"][0];
    let with =
        |repo: usize, job: usize, said: &serde_json::Value| said["repos"][repo]["jobs"][job].get("with").cloned();
    assert_eq!(with(0, 0, &said), None, "{said}");
    assert!(!is_fine && one["error"] == "no_run" && one["workflow"] == lean, "{said}");
    assert_eq!(refused(&[], "no_run")["workflow"], lean);

    write(&place.0.join("lean-up"), &proven);
    assert!(place.hand(up, &[]).0);
    place.commit(up, "more.txt", "and more");
    let (is_fine, said) = place.hand(up, &[]);
    assert!(is_fine && said["repos"][0]["jobs"][1]["job"] == "proofs", "its files are those of the run: {said}");
    assert_eq!(with(0, 1, &said), None, "there are no neighbours to say: {said}");
    write(&place.0.join("end-lean"), "failure");
    assert!(!place.hand(up, &[]).0);
    assert_eq!(refused(&[], "run_not_passed")["conclusion"], "failure");
    fs::remove_file(place.0.join("end-lean")).unwrap();

    place.commit(low, "more.txt", "more");
    let (is_fine, said) = place.hand(up, &[]);
    assert!(is_fine && with(1, 1, &said) == Some(serde_json::Value::Null), "a job that doesn't say it: {said}");
    let other = place.0.join(low).display().to_string();
    assert_eq!(refused(&[&other], "unknown_neighbours")["job"], "proofs");
    place.good(low, "git", &["push", "-q", "origin", "--delete", "work/x"]);
    place.good(low, "git", &["reset", "-q", "--hard", "origin/main"]);
    assert!(place.hand(up, &[]).0);
    let said = ship(&[]);
    assert!(said.status.success(), "{}", text(&said));
}

#[test]
fn commits_of_others_on_a_branch_are_not_overwritten() {
    let place = Place::new("others");
    let [low, _] = &place.branches(&[("check.yml", CHECK)]);
    let first = place.commit(low, "more.txt", "more");
    assert!(place.hand(low, &[]).0 && place.on_origin("low") == first);

    place.good(".", "git", &["clone", "-q", "-b", "work/x", &format!("{OWNER}/low"), "elsewhere"]);
    let theirs = place.commit("elsewhere", "theirs.txt", "theirs");
    place.good("elsewhere", "git", &["push", "-q", "origin", "work/x"]);
    place.commit(low, "more.txt", "and more");
    let (is_fine, said) = place.hand(low, &[]);
    assert_eq!(place.on_origin("low"), theirs, "{said}");
    assert!(!is_fine && said["error"] == "unknown_commit" && said["branch"] == "work/x", "{said}");
    assert!(theirs.starts_with(said["commit"].as_str().unwrap()), "{said}");

    // They push once more between the look and the push.
    let later = place.commit("elsewhere", "theirs.txt", "later");
    place.good(low, "git", &["fetch", "-q", "origin", "work/x"]);
    place.good("elsewhere", "git", &["push", "-q", "origin", "HEAD:refs/heads/held"]);
    let slip = format!(
        "#!/bin/sh\nPATH=${{PATH#*:}}\ncase \" $* \" in *\" push \"*) git -C '{}' update-ref refs/heads/work/x {later} ;; esac\nexec git \"$@\"\n",
        place.0.join("origin/low").display()
    );
    write(&place.0.join("bin/git"), &slip);
    fs::set_permissions(place.0.join("bin/git"), fs::Permissions::from_mode(0o755)).unwrap();
    let (is_fine, said) = place.hand(low, &[]);
    fs::remove_file(place.0.join("bin/git")).unwrap();
    assert!(!is_fine && place.on_origin("low") == later, "{said}");
}

#[test]
fn what_the_ci_has_judged_is_shipped_without_a_test_here() {
    let place = Place::new("work");
    let trees = place.branches(&[("check.yml", CHECK)]);
    let [low, up] = &trees;
    let commit = |tree: &str, file: &str, text: &str| _ = place.commit(tree, file, text);
    let hand_with = |more: &[&str]| place.hand(low, more);
    let hand = || hand_with(&[]);
    let of = |name: &str| place.good(&format!("{name}/.worktrees/x"), "git", &["rev-parse", "HEAD"]);

    write(&place.0.join(low).join("src/lib.rs"), "pub fn cost() -> u32 {\n    2\n}\n");
    let (is_fine, said) = hand();
    assert!(!is_fine && said["error"] == "uncommitted" && said["files"] == serde_json::json!(["src/lib.rs"]), "{said}");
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
    for (file, text, why) in
        [("none", "", "no_run"), ("status", "in_progress", "not_over"), ("other", "", "other_neighbours")]
    {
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
        assert!(!said.status.success() && fault(&said)["error"] == why, "{why}: {}", text(&said));
        for tree in &trees {
            assert_eq!(place.good(tree, "git", &["status", "--short", "Cargo.lock", "AGENTS.md"]), "");
        }
        fault(&said)
    };
    let said = refused("run_not_passed");
    assert_eq!([&said["run"], &said["status"], &said["conclusion"]], ["https://x/up", "completed", "failure"]);
    fs::remove_file(place.0.join("end-up")).unwrap();
    fs::remove_file(place.0.join("attempt-up")).unwrap();
    assert_eq!(refused("other_neighbours")["with"], serde_json::json!({"low":"01d"}));
    write(&place.0.join("attempt-up"), "2");
    write(&place.0.join(up).join("more.txt"), "more");
    assert_eq!(refused("not_as_committed")["files"], serde_json::json!(["more.txt"]));
    commit(up, "more.txt", "more");
    assert_eq!(refused("no_run")["workflow"], ".github/workflows/check.yml");
    commit(up, "AGENTS.md", "By hand.\n");
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);
    assert_eq!(refused("not_as_committed")["files"], serde_json::json!(["AGENTS.md"]));
    place.good(up, "git", &["reset", "-q", "--hard", "HEAD~1"]);
    commit(up, ".github/workflows/check.yml", "on:\n  push:\n    branches: ['work/**']\n");
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);
    refused("other_workflows");
    place.good(up, "git", &["reset", "-q", "--hard", "HEAD~1"]);
    place.good(up, "git", &["push", "-q", "-f", "origin", "work/x"]);

    let code = place.0.join(up).join("src/lib.rs");
    write(&place.0.join("meanwhile"), &code.display().to_string());
    refused("changed_since_ci");
    place.good(up, "git", &["checkout", "-q", "src/lib.rs"]);
    write(&place.0.join("packages"), &"0".repeat(64));
    refused("other_packages");
    fs::remove_file(place.0.join("packages")).unwrap();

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
    let remove = |name: &str| fault(&place.call(name, "formal", &["worktree", "remove", "x"]));
    assert_eq!(remove("up")["origin"], "deleted");
    assert_eq!(branch("up"), "");
    let there = place.good("low", "git", &["commit-tree", "-m", "of others", "HEAD^{tree}"]);
    place.good("low", "git", &["push", "-q", "-f", "origin", &format!("{there}:refs/heads/work/x")]);
    let said = remove("low");
    assert!(said["origin"] == "kept" && !branch("low").is_empty(), "{said}");
    assert_eq!(fs::read_to_string(place.0.join("forgotten")).unwrap(), "up 5\n", "only the caches of a deleted branch");
}

#[test]
fn scratch_copy_is_untouched_and_a_second_sibling_requires_a_choice() {
    let place = Place::new("consumer");
    let origin = format!("{OWNER}/up");
    let copy = |name: &str| {
        place.good(".", "git", &["clone", "-q", &origin, name]);
        place.good(name, "formal", &["gen"]);
        place.good(name, "git", &["rev-parse", "HEAD"])
    };
    let scratch = copy("scratch/up");
    let source = place.0.join("scratch/up/src/lib.rs");
    fs::write(&source, "pending").unwrap();
    fs::write(place.0.join("low/src/lib.rs"), "pub fn cost() -> u32 {\n    3\n}\n").unwrap();
    place.good("low", "formal", &["ship", "sibling"]);
    assert_eq!(place.good("scratch/up", "git", &["rev-parse", "HEAD"]), scratch);
    assert_eq!(fs::read_to_string(source).unwrap(), "pending");
    let current = place.good("up", "git", &["rev-parse", "HEAD"]);
    assert_ne!(current, scratch);
    assert_eq!(copy("another"), current);
    fs::write(place.0.join("low/src/lib.rs"), "pub fn cost() -> u32 {\n    4\n}\n").unwrap();
    let blocked = place.call("low", "formal", &["ship", "ambiguous"]);
    assert!(!blocked.status.success());
    assert_eq!(fault(&blocked)["error"], "ambiguous_checkout");
    assert_eq!(place.good("up", "git", &["rev-parse", "HEAD"]), current);
    assert_eq!(place.good("another", "git", &["rev-parse", "HEAD"]), current);
}
