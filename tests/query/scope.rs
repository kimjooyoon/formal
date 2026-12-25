use std::collections::BTreeSet;
use std::os::unix::process::CommandExt;
use std::time::Duration;

use super::*;

const PLANTED: &str = "FORMAL_PLANTED";
const LONGEST: Duration = Duration::from_secs(1200);

type Tests = BTreeSet<(String, String)>;

// What an agent chose from the answers alone.
#[derive(Clone)]
struct Selection {
    repos: BTreeSet<String>,
    linked: Tests,
}

// What every test of every repository said, asked without any index.
#[derive(Default)]
struct Run {
    passed: Tests,
    failed: Tests,
    ignored: Tests,
    unfinished: BTreeSet<String>,
    ms: BTreeMap<String, u128>,
}

#[derive(Debug, Default)]
struct Verdict {
    uncalled: BTreeSet<String>,
    missing_commands: BTreeSet<String>,
    missing_tests: Tests,
    over_commands: BTreeSet<String>,
    over_tests: Tests,
    unknown: Tests,
    unknown_commands: BTreeSet<String>,
}

// Whether the chosen checks were called, and whether a test was missed, are two questions.
fn judge(chosen: &Selection, called: &BTreeSet<String>, before: &Run, planted: &Run) -> Verdict {
    let hurt: Tests = planted.failed.intersection(&before.passed).cloned().collect();
    let said: Tests = planted.failed.union(&planted.passed).cloned().collect();
    let all: Tests =
        before.passed.iter().chain(&before.failed).chain(&before.ignored).chain(&chosen.linked).cloned().collect();
    let unknown: Tests = all.into_iter().filter(|test| !before.passed.contains(test) || !said.contains(test)).collect();
    let hurt_repos: BTreeSet<String> = hurt.iter().map(|(repo, _)| repo.clone()).collect();
    let is_whole = |run: &Run, repo: &String| run.ms.contains_key(repo) && !run.unfinished.contains(repo);
    let is_known = |repo: &&String| is_whole(before, repo) && is_whole(planted, repo);
    Verdict {
        uncalled: chosen.repos.difference(called).cloned().collect(),
        missing_commands: hurt_repos.difference(&chosen.repos).cloned().collect(),
        missing_tests: hurt.difference(&chosen.linked).cloned().collect(),
        over_commands: chosen.repos.difference(&hurt_repos).filter(is_known).cloned().collect(),
        over_tests: chosen.linked.difference(&hurt).filter(|test| !unknown.contains(*test)).cloned().collect(),
        unknown,
        unknown_commands: chosen.repos.iter().filter(|repo| !is_known(repo)).cloned().collect(),
    }
}

impl Verdict {
    // How much of the time of all tests the chosen ones take. Says nothing once anything was missed.
    fn speed(&self, chosen: &Selection, all: &Run) -> Result<f64, String> {
        let missed = self.missing_commands.len() + self.missing_tests.len();
        if missed + self.uncalled.len() > 0 {
            return Err(format!("refused: {missed} missing, {} not called", self.uncalled.len()));
        }
        let of = |repos: &BTreeSet<String>| repos.iter().filter_map(|repo| all.ms.get(repo)).sum::<u128>() as f64;
        Ok(of(&chosen.repos) / of(&all.ms.keys().cloned().collect()))
    }

    fn print(&self, name: &str) {
        for (what, count) in [
            ("uncalled", self.uncalled.len()),
            ("missing_commands", self.missing_commands.len()),
            ("missing_tests", self.missing_tests.len()),
            ("over_commands", self.over_commands.len()),
            ("over_tests", self.over_tests.len()),
            ("unknown", self.unknown.len()),
            ("unknown_commands", self.unknown_commands.len()),
        ] {
            measured(&format!("scope.{name}.{what}"), count, "found");
        }
        for (repo, test) in &self.missing_tests {
            println!("answered scope.{name}.missing = {repo} {test}");
        }
    }
}

// Fails in whatever runs the function that starts there, only when asked to.
fn plant(text: &str, line: usize) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    if lines[line - 1].contains("const fn") {
        return None;
    }
    let open = (line - 1..lines.len()).find(|at| lines[*at].ends_with(['{', ';', '}']))?;
    lines[open].ends_with('{').then_some(())?;
    lines[open] += &format!(" if ::std::env::var_os(\"{PLANTED}\").is_some() {{ panic!(\"planted\") }}");
    Some(lines.join("\n") + "\n")
}

fn run(root: &Path, repos: &[&str], planted: bool, settings: impl Fn(&str) -> Vec<String>) -> Run {
    let mut all = Run::default();
    for repo in repos {
        let output = root.join(format!("{repo}.{}", if planted { "planted" } else { "before" }));
        let file = fs::File::create(&output).unwrap();
        let mut command = Command::new("cargo");
        command.args(["test", "--offline", "--workspace", "--all-targets", "--no-fail-fast"]).args(settings(repo));
        command.current_dir(root.join(repo)).env("CARGO_TARGET_DIR", root.join("build")).env_remove("FORMAL_ROOT");
        command.envs([("CARGO_PROFILE_DEV_DEBUG", "0"), ("CARGO_TERM_COLOR", "never"), ("RUST_BACKTRACE", "0")]);
        command.stdout(file.try_clone().unwrap()).stderr(file).process_group(0);
        if planted {
            command.env(PLANTED, "1");
        }
        let start = Instant::now();
        let mut child = command.spawn().unwrap();
        let is_done = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if start.elapsed() > LONGEST {
                _ = Command::new("kill").args(["-9", "--", &format!("-{}", child.id())]).status();
                child.wait().unwrap();
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        all.ms.insert(repo.to_string(), start.elapsed().as_millis());
        let said = String::from_utf8_lossy(&fs::read(&output).unwrap()).into_owned();
        let is_built = said.lines().any(|line| line.starts_with("test result: "));
        if !is_done || !is_built {
            all.unfinished.insert(repo.to_string());
        }
        for line in said.lines() {
            let Some((name, end)) = line.strip_prefix("test ").and_then(|line| line.split_once(" ... ")) else {
                continue;
            };
            let test = (repo.to_string(), name.trim_end_matches(" - should panic").to_string());
            if end.ends_with("FAILED") {
                all.failed.insert(test);
            } else if end.starts_with("ignored") {
                all.ignored.insert(test);
            } else if end.ends_with("ok") {
                all.passed.insert(test);
            }
        }
    }
    // One name in two targets counts as failed if it fails in one of them.
    all.passed = all.passed.difference(&all.failed).cloned().collect();
    all
}

fn strings(of: &Value, key: &str) -> BTreeSet<String> {
    of.as_array().into_iter().flatten().map(|one| one[key].as_str().unwrap().to_string()).collect()
}

fn chosen(session: &mut Session, names: &str) -> Selection {
    let checks = session.ask("checks");
    let linked = session.ask(&format!("tests {names}"));
    let of = |row: &Value| (row["repo"].as_str().unwrap().to_string(), row["name"].as_str().unwrap().to_string());
    Selection {
        repos: strings(&checks.answer()["checks"], "repo"),
        linked: linked.answer()["linked"].as_array().unwrap().iter().map(of).collect(),
    }
}

// The plans of all inputs at once, put together again for each, are those of each input alone.
fn differing(session: &mut Session, names: &[&str]) -> usize {
    let both = session.ask(&format!("checks-each {}", names.join(" "))).answer().clone();
    let is_other = |(at, name): &(usize, &&str)| {
        let mut plan = both["plans"][both["plan_ids"][*at].as_u64().unwrap() as usize].clone();
        plan["linked_count"] = both["linked_counts"][*at].clone();
        &plan != session.ask(&format!("checks {name}")).answer()
    };
    names.iter().enumerate().filter(is_other).count()
}

// Two crates that compile. `cost` is a name that the index of these tests can't follow.
pub fn compiled(name: &str, uses: &[&str]) -> Place {
    let place = Place::new(name, 1);
    place.write("lower/src/lib.rs", "pub mod fees;\n");
    fs::remove_file(place.0.join("lower/src/logs.rs")).unwrap();
    place.write("lower/src/fees.rs", &format!("{FEES}\n#[test]\nfn right() {{\n    assert_eq!(fee(1), 5);\n}}\n"));
    let alias = "use lower::fees::fee as cost;\n\npub fn total() -> u64 {\n    cost(1)\n}\n";
    place.write("upper/src/alias.rs", alias);
    let (mut lib, mut tests) = ("pub mod alias;\n".to_string(), "use upper::alias::total;\n".to_string());
    if uses == ["alias"] {
        fs::remove_file(place.0.join("upper/src/page0.rs")).unwrap();
    } else {
        lib += "pub mod page0;\n";
        tests += "use upper::page0::page0;\n";
    }
    place.write("upper/src/lib.rs", &lib);
    tests += "\n";
    for one in uses {
        tests += match *one {
            "alias" => "#[test]\nfn total_is_right() {\n    total();\n}\n\n",
            "page" => "#[test]\nfn page_is_right() {\n    page0();\n}\n\n",
            "idle" => "#[test]\nfn idle_is_right() {\n    let _ = || page0();\n}\n\n",
            _ => "#[test]\n#[ignore]\nfn late_is_right() {\n    page0();\n}\n\n",
        };
    }
    place.write("upper/tests/pages.rs", &format!("#![allow(unused_imports)]\n{tests}"));
    let edition = "edition = \"2024\"\n";
    place.write("lower/Cargo.toml", &format!("[package]\nname = \"lower\"\nversion = \"0.1.0\"\n{edition}"));
    let uses = "[dependencies]\nlower = { path = \"../lower\" }\n";
    place.write("upper/Cargo.toml", &format!("[package]\nname = \"upper\"\nversion = \"0.1.0\"\n{edition}{uses}"));
    for repo in ["lower", "upper"] {
        let folder = place.0.join(repo);
        let done =
            Command::new("cargo").args(["generate-lockfile", "--offline"]).current_dir(&folder).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-qm", "compiles"]);
    }
    place.edit("lower/src/fees.rs", "n * 5", "5 * n");
    place
}

fn names(of: &Tests) -> Vec<&str> {
    of.iter().map(|(_, name)| &**name).collect()
}

fn all(of: &BTreeSet<String>) -> Vec<&str> {
    of.iter().map(|one| &**one).collect()
}

fn in_a_copy(place: &Place) -> (Selection, Run, Run) {
    let mut session = place.open();
    let chosen = chosen(&mut session, "fees::fee");
    let each = session.ask("checks-each fees::fee").answer().clone();
    assert_eq!(strings(&each["plans"][0]["checks"], "repo"), chosen.repos, "both questions see the same edges");
    let file = place.0.join("lower/src/fees.rs");
    let text = fs::read_to_string(&file).unwrap();
    let line = text.lines().position(|line| line.contains("fn fee(")).unwrap() + 1;
    fs::write(&file, plant(&text, line).unwrap()).unwrap();
    let [before, planted] = [false, true].map(|planted| run(&place.0, &["lower", "upper"], planted, |_| Vec::new()));
    (chosen, before, planted)
}

#[test]
fn a_planted_failure_shows_what_every_question_misses() {
    let place = compiled("scope-missed", &["alias", "page"]);
    let (chosen, before, planted) = in_a_copy(&place);
    let verdict = judge(&chosen, &chosen.repos, &before, &planted);
    assert_eq!(names(&verdict.missing_tests), ["total_is_right"]);
    assert!(verdict.missing_commands.is_empty() && verdict.uncalled.is_empty(), "{verdict:?}");
    assert_eq!(verdict.speed(&chosen, &before).unwrap_err(), "refused: 1 missing, 0 not called");

    let place = compiled("scope-missed-command", &["alias"]);
    let (chosen, before, planted) = in_a_copy(&place);
    let verdict = judge(&chosen, &chosen.repos, &before, &planted);
    assert_eq!(all(&chosen.repos), ["lower"]);
    assert_eq!(all(&verdict.missing_commands), ["upper"]);
    assert!(verdict.speed(&chosen, &before).is_err());
}

#[test]
fn not_called_and_missed_and_over_and_unknown_are_told_apart() {
    let place = compiled("scope-called", &["page", "idle", "late"]);
    let verify = |place: &Place| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_formal"));
        let done = command.arg("verify").current_dir(place.0.join("upper")).envs(place.envs()).output().unwrap();
        (done.status.success(), serde_json::from_slice::<Value>(&done.stdout).unwrap_or_default())
    };
    let (chosen, before, planted) = in_a_copy(&place);
    let (is_right, report) = verify(&place);
    assert!(is_right);
    let called = strings(&report["checks"], "repo");
    let verdict = judge(&chosen, &called, &before, &planted);
    assert!(verdict.uncalled.is_empty() && verdict.missing_tests.is_empty(), "{verdict:?}");
    assert!(verdict.missing_commands.is_empty() && verdict.over_commands.is_empty(), "{verdict:?}");
    assert_eq!(names(&verdict.over_tests), ["idle_is_right"]);
    assert_eq!(names(&verdict.unknown), ["late_is_right"]);
    assert_eq!(verdict.speed(&chosen, &before), Ok(1.0));

    let verdict = judge(&chosen, &BTreeSet::from(["lower".to_string()]), &before, &planted);
    assert_eq!(all(&verdict.uncalled), ["upper"]);
    assert!(verdict.missing_tests.is_empty() && verdict.missing_commands.is_empty(), "{verdict:?}");
    assert_eq!(verdict.speed(&chosen, &before).unwrap_err(), "refused: 0 missing, 1 not called");

    let mut wider = chosen.clone();
    wider.repos.insert("never-run".into());
    let verdict = judge(&wider, &wider.repos, &before, &planted);
    assert_eq!(all(&verdict.unknown_commands), ["never-run"]);
    assert!(verdict.over_commands.is_empty(), "{verdict:?}");

    // A plan that still stands says nothing about its tests.
    let basis = place.open().ask("handoff").answer()["basis"].as_str().unwrap().to_string();
    place.edit("upper/tests/pages.rs", "    page0();", "    assert_eq!(page0(), 1);");
    let changed = place.open().ask(&format!("reuse {basis}")).answer()["basis"].as_str().unwrap().to_string();
    let reply = place.open().ask(&format!("reuse {changed}"));
    assert_eq!(reply.answer()["current"], true);
    assert_eq!(reply.answer()["ran"], false);
    assert!(!verify(&place).0, "the plan stands, its tests fail");
}

struct Pinned {
    name: &'static str,
    repo: &'static str,
    commit: &'static str,
    wtn: &'static str,
}

// Commits as they were made, with the others as `wtn` had them then.
const PINNED: [Pinned; 3] = [
    Pinned { name: "cross-repo", repo: "deals", commit: "466a6f909348ed17a0ad1d9dad56a9fd73146f45", wtn: "39d7706" },
    Pinned { name: "rename", repo: "lines", commit: "bccec7a8063bfab0faff8fb056c18f94a95216d1", wtn: "6496264" },
    Pinned { name: "delete", repo: "deals", commit: "27bac23", wtn: "55b2455" },
];
const PARTS: [&str; 5] = ["lines", "needs", "deals", "wtn", "formal"];

fn checked_out(root: &Path, around: &Path, one: &Pinned) {
    fs::create_dir_all(root.join("cache/formal")).unwrap();
    let lock = git(&around.join("wtn"), &["show", &format!("{}:Cargo.lock", one.wtn)]);
    let mut known = String::new();
    for repo in PARTS {
        let (from, to) = (around.join(repo), root.join(repo));
        if !to.is_dir() {
            git(root, &["clone", "-q", "--shared", "--no-checkout", &from.display().to_string(), repo]);
            git(&to, &["remote", "set-url", "origin", git(&from, &["remote", "get-url", "origin"]).trim()]);
        }
        let used = lock.lines().find_map(|line| line.split_once(&format!("/{repo}#")));
        let commit = match used {
            _ if repo == one.repo => one.commit,
            Some((_, commit)) => commit.trim_end_matches('"'),
            None => one.wtn,
        };
        git(&to, &["checkout", "-q", "--force", "--detach", commit]);
        git(&to, &["clean", "-fdq"]);
        known += &format!("{}\n", to.display());
    }
    // The change as its author had it before the commit.
    git(&root.join(one.repo), &["reset", "-q", "--soft", "HEAD^"]);
    fs::write(root.join("cache/formal/builds"), known).unwrap();
}

// Where the functions start that the change touched, besides tests.
fn touched(folder: &Path) -> BTreeSet<(String, usize, String)> {
    let diff = git(folder, &["diff", "HEAD", "-U0", "--no-ext-diff", "--", "src"]);
    let (mut file, mut found) = (String::new(), BTreeSet::new());
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            file = path.trim_start_matches("b/").into();
        }
        let Some(at) = line.strip_prefix("@@ ").and_then(|rest| rest.split('+').nth(1)) else { continue };
        if file.ends_with("tests.rs") || file == "/dev/null" {
            continue;
        }
        let mut numbers = at.split([',', ' ']);
        let start: usize = numbers.next().unwrap().parse().unwrap();
        let count =
            if at.split(' ').next().unwrap().contains(',') { numbers.next().unwrap().parse().unwrap() } else { 1 };
        let text = fs::read_to_string(folder.join(&file)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for changed in start..start + count {
            let depth = |line: &str| line.len() - line.trim_start().len();
            let its = lines[changed - 1];
            if its.trim().is_empty() {
                continue;
            }
            let is_around = |at: &usize| {
                real::named(lines[*at]).is_some() && (*at == changed - 1 || depth(lines[*at]) < depth(its))
            };
            let Some(at) = (0..changed).rev().find(is_around) else { continue };
            if at == 0 || !lines[at - 1].trim().starts_with("#[test") {
                found.insert((file.clone(), at + 1, real::named(lines[at]).unwrap().to_string()));
            }
        }
    }
    found
}

#[test]
#[ignore = "a measurement"]
fn scopes_of_pinned_commits() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let Some(around) = here.ancestors().find(|folder| PARTS.iter().all(|repo| folder.join(repo).join(".git").is_dir()))
    else {
        return;
    };
    let root = here.join("target/pinned");
    let _held = held(&root);
    for one in &PINNED {
        checked_out(&root, around, one);
        let folder = root.join(one.repo);
        let mut session =
            Session::open(&root.join("wtn"), &[("XDG_CACHE_HOME", root.join("cache").display().to_string())]);
        let mut ids = Vec::new();
        let (mut planted, mut skipped) = (BTreeMap::<String, String>::new(), 0);
        for (file, line, name) in touched(&folder) {
            let reply = session.ask(&format!("ids {name}"));
            // An ID starts where the comment above the function does.
            let place = format!("{}/{file}:", one.repo);
            let start = |id: &&str| id.strip_prefix(&place)?.split('~').next()?.parse::<usize>().ok();
            let above = |id: &&str| start(id).is_some_and(|start| start <= line);
            let ids_there = reply.value["answer"].as_array().into_iter().flatten().filter_map(Value::as_str);
            let id = ids_there.filter(above).max_by_key(start);
            assert!(id.is_some(), "{place}{line} {name}: {}", reply.text);
            let text = planted.entry(file.clone()).or_insert_with(|| fs::read_to_string(folder.join(&file)).unwrap());
            let (Some(id), Some(next)) = (id, plant(text, line)) else {
                skipped += 1;
                println!("answered scope.{}.skipped = {file}:{line} {name}", one.name);
                continue;
            };
            ids.push(id.to_string());
            *text = next;
        }
        assert!(!ids.is_empty(), "{}", one.name);
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let chosen = chosen(&mut session, &ids.join(" "));
        measured(&format!("scope.{}.functions", one.name), ids.len(), "planted");
        measured(&format!("scope.{}.skipped", one.name), skipped, "functions");
        measured(&format!("scope.{}.each_other", one.name), differing(&mut session, &ids), "plans");
        measured(&format!("scope.{}.linked", one.name), chosen.linked.len(), "tests");
        println!("answered scope.{}.repos = {}", one.name, all(&chosen.repos).join(" "));
        drop(session);

        planted.iter().for_each(|(file, text)| fs::write(folder.join(file), text).unwrap());
        let settings = |repo: &str| {
            let lock = fs::read_to_string(root.join(repo).join("Cargo.lock")).unwrap();
            let used = PARTS.iter().filter(|other| lock.contains(&format!("kimjooyoon/{other}")));
            let patch = |other: &&str| {
                let path = root.join(other);
                let address = format!("https://github.com/kimjooyoon/{other}");
                ["--config".to_string(), format!("patch.\"{address}\".{other}.path=\"{}\"", path.display())]
            };
            used.flat_map(patch).collect()
        };
        let repos = ["lines", "needs", "deals", "wtn"];
        let [before, after] = [false, true].map(|planted| {
            let done = run(&root, &repos, planted, settings);
            repos.iter().for_each(|repo| _ = git(&root.join(repo), &["checkout", "-q", "--", "Cargo.lock"]));
            done
        });
        measured(&format!("scope.{}.tests", one.name), before.passed.len(), "passed");
        println!(
            "answered scope.{}.unfinished = {}",
            one.name,
            all(&before.unfinished.union(&after.unfinished).cloned().collect()).join(" ")
        );
        let verdict = judge(&chosen, &chosen.repos, &before, &after);
        verdict.print(one.name);
        match verdict.speed(&chosen, &after) {
            Ok(part) => measured(&format!("scope.{}.time", one.name), format!("{part:.2}"), "of all"),
            Err(why) => println!("answered scope.{}.time = {why}", one.name),
        }
    }
    // Gigabytes, which would soon cost this repository all its builds.
    fs::remove_dir_all(root.join("build")).unwrap();
}
