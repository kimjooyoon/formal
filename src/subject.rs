use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fault::{Fault, fault};
use crate::{Result, Scratch, blank, digest, git, output, rules, setup, ship, tasks, worktree, write};

const LOOK: &str = "look";
const CALLS: &str = "calls";
const KINDS: &str = "kinds";
const TRIES: &str = "tries";
const VOID: &str = "void";
const NESTED: &str = "FORMAL_TRIAL";
const SHOWN: usize = 3;
// Nobody answers there: a subject that ships or fetches reaches nothing.
const NOWHERE: &str = "https://trial.invalid";

// One agent under trial: its own repository, and beside it the program that keeps what it asks and what it is told.
pub struct Subject {
    run: String,
    folder: PathBuf,
}

pub struct Verdict {
    pub is_solved: bool,
    pub said: Value,
    // What was judged: the same again is no other try.
    pub of: String,
}

impl Verdict {
    // Of a patch that there is nothing to judge in.
    pub fn rejected(said: Value, patch: impl Into<String>) -> Verdict {
        Verdict { is_solved: false, said, of: patch.into() }
    }
}

#[derive(Serialize, Deserialize)]
struct Try {
    of: String,
    solved: bool,
    calls: usize,
    bytes: usize,
}

fn home() -> Result<PathBuf> {
    Ok(setup::cache()?.join("trials"))
}

impl Subject {
    pub fn new(
        case: &str,
        name: Option<&str>,
        kinds: &[&str],
        put: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Subject> {
        Self::within(&home()?, case, name, kinds, put)
    }

    fn within(
        home: &Path,
        case: &str,
        name: Option<&str>,
        kinds: &[&str],
        put: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Subject> {
        let around = home.join(case);
        let name = match name {
            Some(name) => worktree::check_name(name).map(|()| name.to_string())?,
            None => (1..).map(|n: u32| n.to_string()).find(|n| !around.join(n).exists()).ok_or(fault!("no_number"))?,
        };
        let subject = Subject { run: format!("{case}/{name}"), folder: around.join(name) };
        if subject.folder.exists() {
            return Err(fault!("exists", "run": subject.run));
        }
        put(&subject.repo()).and_then(|()| subject.equip(kinds)).inspect_err(|_| {
            _ = fs::remove_dir_all(&subject.folder);
        })?;
        Ok(subject)
    }

    fn equip(&self, kinds: &[&str]) -> Result<()> {
        let at = |file: &str| self.folder.join(file);
        fs::copy(std::env::current_exe()?, at(LOOK))?;
        // Cargo reads this too, so that the repository itself stays as it is.
        let look = at(LOOK).display().to_string();
        write(&at(".cargo/config.toml"), format!("[target.'cfg(all())']\nrunner = [{look:?}, \"trial\", \"call\"]\n"))?;
        let provers = at("cache/formal");
        fs::create_dir_all(&provers)?;
        std::os::unix::fs::symlink(setup::cache()?.join(rules::RATTLE_COMMIT), provers.join(rules::RATTLE_COMMIT))?;
        write(&at(CALLS), "")?;
        write(&at(KINDS), kinds.join(" "))
    }

    fn find(run: &str) -> Result<Subject> {
        let folder = home()?.join(run);
        if !folder.join(CALLS).is_file() || run.contains("..") {
            return Err(no_trial(run));
        }
        Ok(Subject { run: run.into(), folder })
    }

    pub fn repo(&self) -> PathBuf {
        self.folder.join(ship::TOOL)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    pub fn look(&self) -> String {
        format!("{} trial ask", self.file(LOOK).display())
    }

    // What the agent under trial is told, word by word, and how to judge what it did.
    pub fn brief(&self, words: String) -> Value {
        let judge = json!({"argv":["cargo","formal","trial","judge",self.run]});
        json!({"run":self.run,"brief":words,"_links":{"judge":judge}})
    }

    // All that it changed, also in new files.
    pub fn patch(&self, paths: &[&str]) -> Result<String> {
        git(&self.repo(), &["add", "-A", "-N"])?;
        diff(&self.repo(), &[&["HEAD", "--"], paths].concat())
    }

    // From the start until it last changed or asked something.
    fn seconds(&self) -> Result<u64> {
        let changed = git(&self.repo(), &["status", "--porcelain", "--untracked-files=all"])?;
        let files = changed.lines().filter_map(|line| line.trim_start().split_once(' '));
        let files = files.map(|(_, file)| self.repo().join(file.trim()));
        let files = files.chain([self.file(CALLS), self.file(tasks::ANSWER)]);
        let last = files.filter_map(|file| fs::metadata(file).ok()?.modified().ok()).max();
        let start = fs::metadata(self.file(KINDS))?.modified()?;
        Ok(last.and_then(|last| last.duration_since(start).ok()).unwrap_or_default().as_secs())
    }

    fn judged(&self, verdict: Verdict) -> Result<Value> {
        let said = String::from_utf8_lossy(&fs::read(self.file(CALLS))?).into_owned();
        let (calls, errors) = read(&said);
        let turns = said.lines().filter(|line| *line == TURN).count();
        let of = digest(verdict.of);
        let mut tries = self.tries();
        if tries.last().is_none_or(|last| last.of != of) {
            tries.push(Try { of, solved: verdict.is_solved, calls, bytes: said.len() });
            let lines = tries.iter().map(serde_json::to_string).collect::<std::result::Result<Vec<_>, _>>()?;
            write(&self.file(TRIES), lines.join("\n"))?;
        }
        Ok(json!({"run":self.run,"solved":verdict.is_solved,"said":verdict.said,"try":tries.len(),
            "solved_first":tries[0].solved,"calls":calls,"turns":turns,"errors":errors,"bytes":said.len(),
            "seconds":self.seconds()?}))
    }

    fn tries(&self) -> Vec<Try> {
        let kept = fs::read_to_string(self.file(TRIES)).unwrap_or_default();
        kept.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }
}

// How many calls a record holds, and how many error lines came back.
fn read(said: &str) -> (usize, usize) {
    let starting = |mark: &str| said.lines().filter(|line| line.starts_with(mark)).count();
    (starting("> "), starting("error: "))
}

fn no_trial(run: &str) -> Fault {
    fault!("no_trial", "run": run)
}

pub fn judge(runs: &[&str]) -> Result<Value> {
    let _held = ship::wait_for(&home()?.join("judge.lock"), "judge")?;
    let judged = |run: &&str| {
        let subject = Subject::find(run)?;
        let verdict = match run.split('/').collect::<Vec<_>>()[..] {
            ["blank", case, _] => blank::judge(case, &subject),
            ["plan", task, _, _] => tasks::judge_plan(task, &subject),
            ["edit", task, _, _] => tasks::judge_edit(task, &subject),
            _ => Err(no_trial(run)),
        };
        subject.judged(verdict?)
    };
    runs.iter().map(judged).collect()
}

// A void run is kept and can be judged, but the arms don't count it. All runs are there, or none is marked.
pub fn void(runs: &[&str]) -> Result<Value> {
    let subjects = runs.iter().map(|run| Subject::find(run)).collect::<Result<Vec<_>>>()?;
    subjects.iter().try_for_each(|subject| write(&subject.file(VOID), ""))?;
    Ok(json!({"void":runs}))
}

// Where patches of copies of this commit are tried, one after another.
pub fn bench(commit: &str) -> Result<PathBuf> {
    Ok(home()?.join("judge").join(commit).join(ship::TOOL))
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
struct Sum {
    solved: usize,
    subjects: usize,
    calls: usize,
    bytes: usize,
}

// What the first tries of each arm came to, over the tasks that both arms have.
pub fn arms(kind: &str, arms: [&str; 2], tasks: &[&str]) -> Result<Value> {
    let home = home()?;
    let mut void = 0;
    let mut of = |task: &str, arm: &str| {
        let mut sum = Sum::default();
        let runs = fs::read_dir(home.join(kind).join(task).join(arm)).into_iter().flatten().flatten();
        let (voided, runs): (Vec<PathBuf>, Vec<PathBuf>) =
            runs.map(|run| run.path()).partition(|run| run.join(VOID).is_file());
        void += voided.len();
        let first = |folder| Subject { run: String::new(), folder }.tries().into_iter().next();
        for one in runs.into_iter().filter_map(first) {
            sum = add(sum, Sum { solved: one.solved.into(), subjects: 1, calls: one.calls, bytes: one.bytes });
        }
        sum
    };
    let (mut sums, mut subjects) = ([Sum::default(); 2], json!({}));
    for task in tasks {
        let both = arms.map(|arm| of(task, arm));
        if both.iter().all(|sum| sum.subjects > 0) {
            sums = [add(sums[0], both[0]), add(sums[1], both[1])];
        }
        subjects[task] = json!(both.map(|sum| sum.subjects));
    }
    let row = |(arm, sum): (&&str, Sum)| {
        let Sum { solved, subjects, calls, bytes } = sum;
        json!({"arm":arm,"solved_first":solved,"subjects":subjects,"calls":calls,"bytes":bytes})
    };
    let rows: Vec<Value> = arms.iter().zip(sums).map(row).collect();
    Ok(json!({"subjects":subjects,"arms":rows,"void":void,"choose":arms[usize::from(is_chosen(sums))]}))
}

fn add(a: Sum, b: Sum) -> Sum {
    Sum {
        solved: a.solved + b.solved,
        subjects: a.subjects + b.subjects,
        calls: a.calls + b.calls,
        bytes: a.bytes + b.bytes,
    }
}

// Fewer calls or bytes are worth nothing where fewer tasks are solved.
fn is_chosen([old, new]: [Sum; 2]) -> bool {
    let per_subject = |of: fn(Sum) -> usize| of(new) * old.subjects < of(old) * new.subjects;
    let is_known = old.subjects > 0 && new.subjects > 0;
    is_known
        && new.solved * old.subjects >= old.solved * new.subjects
        && (per_subject(|sum| sum.calls) || per_subject(|sum| sum.bytes))
}

// The files of the commit, but nothing of its history. New times, so that Cargo sees what an earlier copy had changed.
pub fn copy(commit: &str, folder: &Path) -> Result<()> {
    fs::create_dir_all(folder)?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !["target", ".git"].iter().any(|kept| entry.file_name() == *kept) {
            if entry.file_type()?.is_dir() { fs::remove_dir_all(entry.path())? } else { fs::remove_file(entry.path())? }
        }
    }
    extract(commit, &[], folder)?;
    if !folder.join(".git").exists() {
        git(folder, &["init", "-q", "-b", "main"])?;
        git(folder, &["remote", "add", "origin", &format!("{NOWHERE}/{}", ship::TOOL)])?;
    }
    setup::link(folder)
}

pub fn extract(commit: &str, paths: &[&str], folder: &Path) -> Result<()> {
    let archive = folder.join("archive.tar");
    git(Path::new("."), &[&["archive", "-o", &archive.display().to_string(), commit], paths].concat())?;
    output(Command::new("tar").current_dir(folder).args(["-xmf", "archive.tar"]))?;
    Ok(fs::remove_file(archive)?)
}

pub fn commit(folder: &Path) -> Result<()> {
    git(folder, &["add", "-A"])?;
    let user = ["-c", "user.name=formal", "-c", "user.email=formal@localhost"];
    git(folder, &[&user[..], &["commit", "-q", "--allow-empty", "-m", "start"]].concat()).map(drop)
}

// To the byte: a patch may end in a line that is empty but for its mark.
pub fn diff(folder: &Path, of: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    let done = command.arg("-C").arg(folder).args(["diff", "--no-color", "--no-ext-diff"]).args(of).output()?;
    if !done.status.success() {
        return Err(crate::command_error(&command, String::from_utf8_lossy(&done.stderr).trim()));
    }
    Ok(String::from_utf8(done.stdout)?)
}

// Why the patch can't be applied, if so.
pub fn apply(folder: &Path, patch: &str) -> Result<Option<Value>> {
    if patch.trim().is_empty() {
        return Ok(None);
    }
    write(&folder.join("target/patch"), patch)?;
    let done = git(folder, &["apply", "target/patch"]);
    let last = |fault: Fault| fault.said["said"].as_str().and_then(|said| said.lines().last()).map(str::to_string);
    Ok(done.err().map(|fault| json!({"rejected":"patch","said":last(fault)})))
}

const TURN: &str = "# turn";

// What an agent asks goes through this, by `look trial ask` or as Cargo's runner: another process answers.
pub fn call(args: &[&str]) -> Option<ExitCode> {
    let look = std::env::current_exe().ok()?;
    let done = match args {
        ["trial", "ask"] => recorded(&look, &look, &["query", "-"]),
        ["trial", "call", program, args @ ..] => recorded(&look, Path::new(program), args),
        _ => return None,
    };
    Some(done.unwrap_or_else(|error| {
        println!("{error}");
        ExitCode::FAILURE
    }))
}

fn recorded(look: &Path, program: &Path, args: &[&str]) -> Result<ExitCode> {
    let mut command = Command::new(program);
    command.args(args);
    if std::env::var_os(NESTED).is_some() {
        return Err(command.exec().into());
    }
    let at = |file: &str| look.with_file_name(file);
    let calls = File::options().append(true).open(at(CALLS)).map_err(|_| fault!("no_trial_here"))?;
    let kinds = fs::read_to_string(at(KINDS))?;
    command.env(NESTED, "1").env("XDG_CACHE_HOME", at("cache")).stdout(Stdio::piped());
    if args == ["query", "-"] {
        return session(command, &calls, &kinds, std::io::stdin().lock(), std::io::stdout().lock());
    }
    let mut child = command.spawn()?;
    let mut said = String::new();
    let mut lines = BufReader::new(child.stdout.take().ok_or(fault!("no_pipe"))?);
    let mut line = Vec::new();
    while lines.read_until(b'\n', &mut line)? > 0 {
        std::io::stdout().write_all(&line)?;
        let text = String::from_utf8_lossy(&line);
        said += if ["> ", "error: ", "# "].iter().any(|mark| text.starts_with(mark)) { " " } else { "" };
        said += &text;
        line.clear();
    }
    let status = child.wait()?;
    let name = program.file_stem().unwrap_or_default().to_string_lossy();
    // A test program is named with a hash that every build changes.
    let name = if program.parent().is_some_and(|folder| folder.ends_with("deps")) {
        format!("test {}", name.rsplit_once('-').map_or(&*name, |(name, _)| name))
    } else {
        name.into_owned()
    };
    let end = if said.is_empty() || said.ends_with('\n') { "" } else { "\n" };
    let error = if status.success() { String::new() } else { format!("error: {status}\n") };
    let all = format!("{TURN}\n> {name} {}\n{said}{end}{error}", args.join(" "));
    (&calls).write_all(all.as_bytes())?;
    Ok(code(status))
}

fn code(status: std::process::ExitStatus) -> ExitCode {
    ExitCode::from(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(101))
}

fn session(
    mut command: Command,
    mut calls: &File,
    kinds: &str,
    input: impl BufRead,
    mut to: impl Write,
) -> Result<ExitCode> {
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    let mut asked = child.stdin.take().ok_or(fault!("no_pipe"))?;
    let mut answers = BufReader::new(child.stdout.take().ok_or(fault!("no_pipe"))?);
    calls.write_all(format!("{TURN}\n").as_bytes())?;
    for line in input.lines() {
        let line = line?;
        let kind = line.split_whitespace().next().unwrap_or_default();
        let mut answer = String::new();
        if kinds.is_empty() || kinds.split(' ').any(|known| known == kind) {
            _ = writeln!(asked, "{line}");
            answers.read_line(&mut answer)?;
        } else {
            let only: Vec<&str> = kinds.split(' ').collect();
            answer = fault!("not_in_this_trial", "asked": kind, "only": only).to_string() + "\n";
        }
        let kept = match answer.as_str() {
            "" => "error: no answer\n".into(),
            answer if is_error(answer) => format!("error: {answer}"),
            answer => answer.to_string(),
        };
        calls.write_all(format!("> {line}\n{kept}").as_bytes())?;
        if answer.is_empty() {
            break;
        }
        to.write_all(answer.as_bytes())?;
        to.flush()?;
    }
    drop(asked);
    Ok(code(child.wait()?))
}

fn is_error(answer: &str) -> bool {
    serde_json::from_str::<Value>(answer).is_ok_and(|said| said["error"].is_string())
}

// What the lookup of this version says in a folder.
pub fn answers(folder: &Path, questions: &[String]) -> Result<Vec<Value>> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["query", "-"]).current_dir(folder).env_remove("FORMAL_ROOT").stdin(Stdio::piped());
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let mut asked = child.stdin.take().ok_or(fault!("no_pipe"))?;
    let mut lines = BufReader::new(child.stdout.take().ok_or(fault!("no_pipe"))?).lines();
    let mut all = Vec::new();
    for question in questions {
        writeln!(asked, "{question}")?;
        all.push(serde_json::from_str(&lines.next().ok_or(fault!("no_answer", "asked": question))??)?);
    }
    drop(asked);
    child.wait()?;
    Ok(all)
}

pub struct Ran {
    pub tests: BTreeMap<String, bool>,
    pub flaky: Vec<String>,
}

fn once(place: &Path, args: &[&str]) -> Result<BTreeMap<String, bool>> {
    let start = Instant::now();
    let mut command = crate::cargo(place, &[], args);
    let _scratch = Scratch::new(place, "judge", &mut command)?;
    let cache =
        std::path::absolute(place)?.parent().map_or_else(|| place.join("target/cache"), |run| run.join("cache"));
    let said = command.env("XDG_CACHE_HOME", cache).env_remove("FORMAL_ROOT").output()?;
    crate::record::record("judge", place, Some(start.elapsed().as_secs_f32()));
    let mut tests = BTreeMap::new();
    for ended in String::from_utf8_lossy(&said.stdout).lines().filter_map(crate::order::ended) {
        *tests.entry(ended.test).or_insert(true) &= ended.passed;
    }
    Ok(tests)
}

// Each test and whether it passed, or none if the code doesn't compile. What fails beside others runs once more alone.
pub fn run(place: &Path, args: &[&str], filter: &[&str]) -> Result<Option<Ran>> {
    let mut tests = once(place, &[args, &["--"], filter].concat())?;
    let failed: Vec<String> = tests.iter().filter(|(_, passed)| !**passed).map(|(name, _)| name.clone()).collect();
    let mut flaky = Vec::new();
    if !failed.is_empty() {
        let names: Vec<&str> = failed.iter().map(String::as_str).collect();
        let alone = once(place, &[args, &["--", "--exact", "--test-threads=1"], &names].concat())?;
        flaky = failed.into_iter().filter(|name| alone.get(name) == Some(&true)).collect();
        tests.extend(flaky.iter().map(|name| (name.clone(), true)));
    }
    Ok((!tests.is_empty()).then_some(Ran { tests, flaky }))
}

// How many passed of how many, and the first that failed.
pub fn counted<'a>(tests: impl Iterator<Item = (&'a String, &'a bool)> + Clone) -> Value {
    let failed: Vec<&str> = tests.clone().filter(|(_, passed)| !**passed).map(|(name, _)| name.as_str()).collect();
    let all = tests.count();
    let mut said = json!({"passed":all - failed.len(),"of":all});
    if !failed.is_empty() {
        said["failed"] = json!(failed[..failed.len().min(SHOWN)]);
    }
    said
}

// A verdict that rests on a repeated test says which.
pub fn tell_flaky(said: &mut Value, flaky: Vec<String>) {
    if !flaky.is_empty() {
        said["flaky"] = json!(flaky);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(root: &Path, name: Option<&str>, kinds: &[&str]) -> Result<Subject> {
        Subject::within(root, "blank/case", name, kinds, |repo| {
            fs::create_dir_all(repo)?;
            git(repo, &["init", "-q"])?;
            commit(repo)
        })
    }

    #[test]
    fn a_verdict_names_the_tests_that_had_to_be_repeated() {
        let said = |flaky: &[&str]| {
            let mut said = json!({});
            tell_flaky(&mut said, flaky.iter().map(|test| test.to_string()).collect());
            said
        };
        assert_eq!((said(&[]), said(&["a"])), (json!({}), json!({"flaky":["a"]})));
    }

    #[test]
    fn subjects_share_neither_a_copy_nor_a_count() -> Result<()> {
        let root = crate::tests::folder("subject");
        let [a, b] = [Some("opus"), None].map(|name| subject(&root, name, &[]).unwrap());
        assert_eq!((&*a.run, &*b.run, a.repo() == b.repo()), ("blank/case/opus", "blank/case/1", false));
        assert!(subject(&root, Some("opus"), &[]).is_err(), "what a subject did is kept");
        assert_eq!(subject(&root, None, &[])?.run, "blank/case/2");
        let verdict = |is_solved, of: &str| Verdict { is_solved, said: "x".into(), of: of.into() };
        fs::write(a.file(CALLS), "# turn\n> ids a\n\"b\"\n> ids c\nerror: {\"error\":\"no c\"}\n")?;
        let said = |subject: &Subject, verdict| -> Result<Value> {
            let said = subject.judged(verdict)?;
            Ok(["solved", "try", "solved_first", "calls", "turns", "errors"].map(|name| said[name].clone()).into())
        };
        assert_eq!(said(&a, verdict(false, "one"))?, json!([false, 1, false, 2, 1, 1]));
        assert_eq!(said(&a, verdict(false, "one"))?[1], 1, "nothing changed since");
        assert_eq!(said(&a, verdict(true, "two"))?, json!([true, 2, false, 2, 1, 1]));
        assert_eq!(said(&b, verdict(true, "one"))?, json!([true, 1, true, 0, 0, 0]));
        Ok(fs::remove_dir_all(root)?)
    }

    #[test]
    fn every_question_is_kept_with_its_answer() -> Result<()> {
        let root = crate::tests::folder("session");
        let calls = root.join(CALLS);
        let ask = |script: &str, kinds: &str, asked: &str| {
            let mut to = Vec::new();
            let mut command = Command::new("sh");
            command.args(["-c", script]).stdout(Stdio::piped());
            let _ = session(command, &File::create(&calls).unwrap(), kinds, asked.as_bytes(), &mut to).unwrap();
            (String::from_utf8(to).unwrap(), fs::read_to_string(&calls).unwrap())
        };
        let echo = r#"while read -r a b; do case $a in bad) echo '{"error":"no"}';; end) exit 3;; *) echo "{\"answer\":\"$b\"}";; esac; done"#;
        let (to, kept) = ask(echo, "", "ids a\nbad\n");
        assert_eq!(to, "{\"answer\":\"a\"}\n{\"error\":\"no\"}\n");
        assert_eq!(kept, "# turn\n> ids a\n{\"answer\":\"a\"}\n> bad\nerror: {\"error\":\"no\"}\n");
        let (to, kept) = ask(echo, "ids end", "show a\nend\nids b\n");
        assert_eq!(to, "{\"asked\":\"show\",\"error\":\"not_in_this_trial\",\"only\":[\"ids\",\"end\"]}\n");
        assert_eq!((read(&kept), kept.ends_with("> end\nerror: no answer\n")), ((2, 2), true), "{kept}");
        Ok(fs::remove_dir_all(root)?)
    }

    #[test]
    fn a_cheaper_way_that_solves_less_is_not_chosen() {
        let sum = |solved, subjects, calls| Sum { solved, subjects, calls, bytes: calls };
        assert!(is_chosen([sum(3, 4, 40), sum(3, 4, 9)]) && is_chosen([sum(3, 4, 40), sum(2, 2, 9)]));
        for new in [sum(2, 4, 9), sum(4, 4, 40), sum(0, 0, 0)] {
            assert!(!is_chosen([sum(3, 4, 40), new]), "{new:?}");
        }
        assert!(!is_chosen([sum(0, 0, 0), sum(4, 4, 9)]), "nothing to compare with");
    }

    #[test]
    fn a_test_that_passes_alone_is_flaky_and_no_miss() -> Result<()> {
        let place = crate::tests::folder("flaky");
        write(
            &place.join("Cargo.toml"),
            "[package]\nname = \"here\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
        )?;
        let first = "std::fs::write(\"target/ran\", \"\").unwrap()";
        write(
            &place.join("src/lib.rs"),
            format!(
                "#[test]\nfn good() {{}}\n#[test]\nfn bad() {{ panic!() }}\n#[test]\nfn once() {{ let ran = std::path::Path::new(\"target/ran\").exists(); {first}; assert!(ran) }}\n"
            ),
        )?;
        let ran = run(&place, &["test", "--lib"], &[])?.ok_or("nothing ran")?;
        let wanted = json!({"passed":2,"of":3,"failed":["bad"]});
        assert_eq!((counted(ran.tests.iter()), ran.flaky), (wanted, vec!["once".to_string()]));
        write(&place.join("src/lib.rs"), "wrong")?;
        assert!(run(&place, &["test", "--lib"], &[])?.is_none());
        Ok(fs::remove_dir_all(place)?)
    }

    #[test]
    fn a_patch_that_ends_in_an_empty_line_applies() -> Result<()> {
        let root = crate::tests::folder("patch");
        let subject = subject(&root, None, &[])?;
        let file = subject.repo().join("a");
        write(&file, "a\n\nb\n")?;
        commit(&subject.repo())?;
        write(&file, "c\n\nb\n")?;
        write(&subject.repo().join("new"), "d\n\n")?;
        let patch = subject.patch(&[])?;
        git(&subject.repo(), &["reset", "-q", "--hard"])?;
        assert_eq!(apply(&subject.repo(), &patch)?, None);
        assert_eq!(fs::read_to_string(file)? + &fs::read_to_string(subject.repo().join("new"))?, "c\n\nb\nd\n\n");
        Ok(fs::remove_dir_all(root)?)
    }

    #[test]
    fn failed_tests_are_named() {
        let tests: BTreeMap<String, bool> =
            [("a", true), ("b", false), ("c", false)].map(|(a, b)| (a.into(), b)).into();
        assert_eq!(counted(tests.iter()), json!({"passed":1,"of":3,"failed":["b","c"]}));
        assert_eq!(counted(tests.iter().filter(|(_, passed)| **passed)), json!({"passed":1,"of":1}));
    }
}
