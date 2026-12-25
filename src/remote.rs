use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};
use std::{env, fs};

use serde_json::{Value, json};

use crate::fault::{Fault, fault, text_of};
use crate::ship::{Ci, TOOL, Uses, package, side_by_side, sources, uncommitted, waves, with_origin};
use crate::{Result, git, pin, rules, setup, worktree, write};

const POLL: Duration = Duration::from_secs(15);
// In polls. A run that a push has started is there by then,
const SOON: u32 = 4;
// and over by then.
const LONGEST: u32 = 45 * 4;
const AGAIN: usize = 2;
const WEAKEN: &str = "[weaken]";
const LINES: usize = 40;
const BYTES: usize = 4000;

// The commits of the neighbours that a commit is judged with, by their names.
type Near = BTreeMap<String, String>;

// A commit whose runs are looked at, and nothing else than these.
struct Asked {
    ci: Ci,
    branch: Option<String>,
    workflows: Workflows,
    near: Near,
}

// The workflows that start for a branch, each with the commits whose run speaks for the one that is asked about. Without
// a filter that is only this one. With one, also earlier ones with the same content of its files; it isn't here if the
// branch has changed none of them.
type Workflows = BTreeMap<String, Started>;

struct Started {
    is_filtered: bool,
    holding: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Run {
    id: u64,
    head: String,
    attempt: u64,
    workflow: String,
    status: String,
    conclusion: String,
    url: String,
}

// Hands the commits of this worktree, and of those with its name beside it, to the CI and says how all runs ended.
// To weaken takes as many machines again, so only a commit that says so gets it: one on top of this, with the same files.
pub fn hand(is_weakened: bool) -> Result<Value> {
    let here = Path::new(".").canonicalize()?;
    let branch = git(&here, &["branch", "--show-current"])?;
    let Some(name) = branch.strip_prefix(rules::BRANCH_PREFIX) else {
        let form = format!("{}NAME", rules::BRANCH_PREFIX);
        return Err(fault!("not_a_work_branch", "branch": branch, "form": form).next(&["worktree", "new", "NAME"]));
    };
    let folders = beside(&here, name, &branch)?;
    for folder in &folders {
        let changed = uncommitted(folder)?;
        if !changed.is_empty() {
            return Err(fault!("uncommitted", "folder": folder, "files": changed));
        }
        with_origin(folder, &["fetch", "-q", "origin", rules::BASE_BRANCH])?;
    }
    let is_handed = |folder: &PathBuf, seen: &str| -> Result<bool> {
        let own = git(folder, &["rev-list", "-1", &format!("origin/{}..HEAD", rules::BASE_BRANCH)])?;
        // What an earlier call has left there would be tested with the others.
        Ok(*folder == here || !own.is_empty() || !seen.is_empty())
    };
    let (mut handed, mut there) = (BTreeMap::new(), BTreeMap::new());
    for folder in folders {
        let seen = published(&folder, &branch)?;
        if is_handed(&folder, &seen)? {
            // They were made elsewhere, and a push over them would lose them.
            if !seen.is_empty() && git(&folder, &["cat-file", "-e", &format!("{seen}^{{commit}}")]).is_err() {
                let next = ["git", "fetch", "origin", &branch];
                return Err(unknown(&branch, &seen).with("folder", folder).then(&next));
            }
            there.insert(package(&folder)?, seen);
            handed.insert(package(&folder)?, folder);
        }
    }
    let mut heads = heads(&handed)?;
    if is_weakened {
        let mark = git(&here, &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", WEAKEN])?;
        heads.insert(package(&here)?, mark);
    }
    // Whoever is used is there before the CI of its users looks for it.
    for name in order(&handed)? {
        let lease = format!("--force-with-lease=refs/heads/{branch}:{}", there[&name]);
        let new = format!("{}:refs/heads/{branch}", heads[&name]);
        with_origin(&handed[&name], &["push", "-q", &lease, "origin", &new])?;
    }
    let asked = |(name, folder): (&String, &PathBuf)| -> Result<(String, Asked)> {
        let near = expected(folder, &heads)?;
        let workflows = started(folder, &heads[name])?;
        if workflows.is_empty() {
            return Err(fault!("no_workflow", "repo": name, "commit": heads[name], "branch": branch));
        }
        let mut ci = Ci::new(folder)?;
        ci.head.clone_from(&heads[name]);
        Ok((name.clone(), Asked { ci, branch: Some(branch.clone()), workflows, near }))
    };
    let asked = handed.iter().map(asked).collect::<Result<BTreeMap<_, _>>>()?;
    let repos = side_by_side(asked.iter().map(|(name, asked)| || followed(name, asked)).collect())?;
    let passed = repos.iter().all(|repo| repo["passed"] == true);
    let ship = json!({"argv":["cargo","formal","ship","--ci","MESSAGE","[FOLDER..]"]});
    let next = if passed { json!({"ship":ship}) } else { json!({"again":{"argv":["cargo","formal","ci","--work"]}}) };
    let said = json!({"branch":branch,"passed":passed,"repos":repos,"_links":next});
    if passed { Ok(said) } else { Err(Fault::new(said).with("error", "not_passed").answer()) }
}

fn beside(here: &Path, name: &str, branch: &str) -> Result<BTreeSet<PathBuf>> {
    let main = worktree::main_checkout()?;
    let around = main.parent().ok_or(fault!("no_folder"))?;
    let mut found = BTreeSet::from([here.to_path_buf()]);
    for entry in fs::read_dir(around)? {
        let folder = entry?.path().join(rules::WORKTREE_FOLDER).join(name);
        let is_one = folder.join(".git").exists() && folder.join("Cargo.lock").exists();
        if is_one && git(&folder, &["branch", "--show-current"])? == branch {
            found.insert(folder.canonicalize()?);
        }
    }
    Ok(found)
}

fn published(folder: &Path, branch: &str) -> Result<String> {
    let said = git(folder, &["ls-remote", "origin", &format!("refs/heads/{branch}")])?;
    Ok(said.split_whitespace().next().unwrap_or_default().to_string())
}

// Origin has the branch at a commit that isn't here.
fn unknown(branch: &str, seen: &str) -> Fault {
    fault!("unknown_commit", "branch": branch, "commit": seen)
}

fn heads(folders: &BTreeMap<String, PathBuf>) -> Result<Near> {
    folders.iter().map(|(name, folder)| Ok((name.clone(), git(folder, &["rev-parse", "HEAD"])?))).collect()
}

fn order(folders: &BTreeMap<String, PathBuf>) -> Result<Vec<String>> {
    let mut uses = Uses::new();
    for (name, folder) in folders {
        let used = sources(&git(folder, &["show", "HEAD:Cargo.lock"])?).into_keys();
        uses.insert(name.into(), used.filter(|used| folders.contains_key(used)).map(PathBuf::from).collect());
    }
    Ok(waves(uses)?.concat().iter().map(|name| name.display().to_string()).collect())
}

fn expected(folder: &Path, heads: &Near) -> Result<Near> {
    let used = sources(&git(folder, &["show", "HEAD:Cargo.lock"])?);
    Ok(heads.iter().filter(|(name, _)| used.contains_key(*name)).map(|(a, b)| (a.clone(), b.clone())).collect())
}

fn workflows(folder: &Path, commit: &str) -> Result<BTreeMap<String, String>> {
    let names = git(folder, &["ls-tree", "-r", "--name-only", commit, pin::WORKFLOWS])?;
    names.lines().map(|name| Ok((name.to_string(), git(folder, &["show", &format!("{commit}:{name}")])?))).collect()
}

// Whether a push to a work branch starts a workflow, and the files it asks for, if not for any.
fn starts(text: &str) -> Option<Vec<String>> {
    let column = |line: &str| line.len() - line.trim_start().len();
    let is_said = |line: &&str| !line.trim().is_empty() && !line.trim().starts_with('#');
    let is_push = |line: &str| line.split('#').next().unwrap_or_default().trim() == "push:";
    let mut lines = text.lines().filter(is_said).skip_while(|line| !is_push(line));
    let Some(push) = lines.next() else {
        let listed = text.lines().filter(is_said).skip_while(|line| *line != "on:").skip(1);
        let is_listed = listed.take_while(|line| line.starts_with([' ', '-'])).any(|line| line.trim() == "- push");
        let is_short = text.lines().any(|line| line.starts_with("on:") && line.contains("push"));
        return (is_short || is_listed).then(Vec::new);
    };
    let block: Vec<&str> = lines.take_while(|line| column(line) > column(push)).map(str::trim).collect();
    let has = |key: &str| block.iter().any(|line| line.starts_with(key));
    // With whatever quotes, or none.
    let pattern = format!("{}**", rules::BRANCH_PREFIX);
    if !block.iter().any(|line| line.contains(&pattern)) && (has("branches:") || has("tags:")) {
        return None;
    }
    let mut paths = block.iter().skip_while(|line| !line.starts_with("paths:"));
    let inline = paths.next().and_then(|line| Some(line.split_once('[')?.1.split_once(']')?.0));
    let paths =
        inline.into_iter().flat_map(|list| list.split(',')).chain(paths.map_while(|line| line.strip_prefix("- ")));
    let paths = paths.map(|path| path.trim().trim_matches(['\'', '"']).to_string());
    let paths: Vec<String> = paths.filter(|path| !path.is_empty()).collect();
    // What Git reads otherwise than GitHub counts as no filter: then a run is asked for each time.
    let is_same = paths.iter().all(|path| !path.contains(['!', '?', '+', '[', '#']));
    Some(if is_same { paths } else { Vec::new() })
}

fn started(folder: &Path, commit: &str) -> Result<Workflows> {
    let mut started = Workflows::new();
    let base = format!("origin/{}", rules::BASE_BRANCH);
    for (name, text) in workflows(folder, commit)? {
        let Some(paths) = starts(&text) else { continue };
        let mut holding = BTreeSet::from([commit.to_string()]);
        if !paths.is_empty() {
            let paths: Vec<String> = paths.iter().map(|path| format!(":(glob){path}")).collect();
            let is_same = |from: &str| -> Result<bool> {
                let mut args = vec!["diff", "--name-only", from, commit, "--"];
                args.extend(paths.iter().map(String::as_str));
                Ok(git(folder, &args)?.is_empty())
            };
            if is_same(&git(folder, &["merge-base", &base, commit])?)? {
                continue;
            }
            for earlier in git(folder, &["rev-list", &format!("{base}..{commit}")])?.lines() {
                if is_same(earlier)? {
                    holding.insert(earlier.to_string());
                }
            }
        }
        started.insert(name, Started { is_filtered: !paths.is_empty(), holding });
    }
    Ok(started)
}

impl Asked {
    // The newest run of each workflow for exactly this commit, or for an earlier one that speaks for it.
    fn runs(&self) -> Result<Vec<Run>> {
        let Ci { repo, head, .. } = &self.ci;
        let path = format!("repos/{repo}/actions/runs?event=push&per_page=100&head_sha={head}");
        const ROW: &str = "[.workflow_runs[]|{id,run_attempt,path,status,conclusion,html_url,head_sha,head_branch}]";
        let ask =
            |path: &str| -> Result<Vec<Value>> { Ok(serde_json::from_str(&self.ci.gh(&["api", path, "--jq", ROW])?)?) };
        let branch = self.branch.as_deref();
        let mut runs = newest(&ask(&path)?, &BTreeSet::from([head.clone()]), branch);
        for (name, Started { holding, .. }) in self.workflows.iter().filter(|(_, started)| started.is_filtered) {
            if !runs.iter().any(|run| run.workflow == *name) {
                let file = name.rsplit('/').next().unwrap_or(name);
                let path = format!("repos/{repo}/actions/workflows/{file}/runs?event=push&per_page=100");
                runs.extend(newest(&ask(&path)?, holding, branch));
            }
        }
        Ok(runs)
    }

    fn missing(&self, runs: &[Run]) -> Option<Fault> {
        let is_missing = |(name, _): &(&String, &Started)| !runs.iter().any(|run| run.workflow == **name);
        let (name, started) = self.workflows.iter().find(is_missing)?;
        let fault = fault!("no_run", "workflow": name);
        // A push starts it only for files that it changes, so the branch has to go there anew.
        Some(match &self.branch {
            Some(branch) if started.is_filtered => fault.then(&["git", "push", "origin", "--delete", branch]),
            _ => fault,
        })
    }

    fn jobs(&self, run: &Run) -> Result<Vec<Value>> {
        let repo = &self.ci.repo;
        let path = format!("repos/{repo}/actions/runs/{}/jobs?filter=latest&per_page=100", run.id);
        const ROW: &str = "[.jobs[]|{id,name,conclusion,
            seconds:(try ((.completed_at|fromdate)-(.started_at|fromdate)) catch 0)}]";
        let mut jobs: Vec<Value> = serde_json::from_str(&self.ci.gh(&["api", &path, "--jq", ROW])?)?;
        for job in &mut jobs {
            let id = job["id"].as_u64().ok_or(fault!("job_without_id", "run": run.url))?;
            const SAID: &str = "[.[]|select(.title==\"tested\")|.message][0]";
            let said = self.ci.gh(&["api", &format!("repos/{repo}/check-runs/{id}/annotations"), "--jq", SAID])?;
            job["tested"] = tested(&said, &run.head).unwrap_or_default();
            if !is_good(&job["conclusion"]) {
                let path = format!("repos/{repo}/actions/jobs/{id}/logs");
                // A newer gh refuses a log with colors without this, an older one doesn't know it.
                let log = self.ci.gh(&["api", "--allow-escape-sequences", &path]);
                job["why"] = match log.or_else(|_| self.ci.gh(&["api", &path])) {
                    Ok(log) => why(&log).into(),
                    Err(fault) => json!({"error":"no_log","why":fault.said}),
                };
            }
        }
        Ok(jobs)
    }

    fn is_with_its_neighbours(&self, job: &Value) -> bool {
        job["tested"].is_null() || job["tested"]["with"] == json!(self.near)
    }

    fn rerun(&self, run: &Run) -> Result<()> {
        let path = format!("repos/{}/actions/runs/{}/rerun", self.ci.repo, run.id);
        self.ci.gh(&["api", "-X", "POST", &path]).map(drop)
    }
}

fn newest(rows: &[Value], heads: &BTreeSet<String>, branch: Option<&str>) -> Vec<Run> {
    let mut newest = BTreeMap::<String, Run>::new();
    let is_asked = |row: &&Value| {
        row["head_sha"].as_str().is_some_and(|head| heads.contains(head))
            && branch.is_none_or(|branch| row["head_branch"] == branch)
    };
    for row in rows.iter().filter(is_asked) {
        let text = |name: &str| row[name].as_str().unwrap_or_default().to_string();
        let number = |name: &str| row[name].as_u64().unwrap_or_default();
        let run = Run {
            id: number("id"),
            head: text("head_sha"),
            attempt: number("run_attempt"),
            workflow: text("path"),
            status: text("status"),
            conclusion: text("conclusion"),
            url: text("html_url"),
        };
        match newest.get(&run.workflow) {
            Some(known) if known.id > run.id => {}
            _ => _ = newest.insert(run.workflow.clone(), run),
        }
    }
    newest.into_values().collect()
}

fn is_good(conclusion: &Value) -> bool {
    matches!(conclusion.as_str(), Some("success" | "skipped"))
}

// What the action has said about a job: COMMIT checks|commands SHA256_OF_PACKAGES [REPOSITORY:COMMIT]..
fn tested(said: &str, head: &str) -> Option<Value> {
    let mut words = said.split_whitespace();
    let (commit, by, others) = (words.next()?, words.next()?, words.next()?);
    let with = words.map(|near| near.split_once(':')).collect::<Option<BTreeMap<&str, &str>>>()?;
    (commit == head).then(|| json!({"by":by,"packages":others,"with":with}))
}

fn followed(name: &str, asked: &Asked) -> Result<Value> {
    let start = Instant::now();
    let poll = env::var("FORMAL_POLL_MS").ok().and_then(|ms| ms.parse().ok()).map_or(POLL, Duration::from_millis);
    let is_past = |polls: u32| start.elapsed() > poll * polls;
    let (mut again, mut waits_for) = (0, BTreeMap::<u64, u64>::new());
    loop {
        let runs = asked.runs()?;
        let is_over =
            |run: &Run| run.status == "completed" && waits_for.get(&run.id).is_none_or(|before| run.attempt > *before);
        // A run that a later push has cancelled may stand there until its successor does.
        let is_settled = !runs.iter().any(|run| run.conclusion == "cancelled") || is_past(SOON);
        let missing = asked.missing(&runs);
        if missing.is_none() && runs.iter().all(is_over) && is_settled {
            let mut judged = Vec::new();
            for run in &runs {
                judged.push((run, asked.jobs(run)?));
            }
            let is_other = |(run, jobs): &&(&Run, Vec<Value>)| {
                run.conclusion == "cancelled" || !jobs.iter().all(|job| asked.is_with_its_neighbours(job))
            };
            let others: Vec<&Run> = judged.iter().filter(is_other).map(|(run, _)| *run).collect();
            if others.is_empty() || again == AGAIN {
                return Ok(answer(name, asked, &judged, others.is_empty()));
            }
            // It met other commits of its neighbours than these.
            for run in others {
                asked.rerun(run)?;
                waits_for.insert(run.id, run.attempt);
            }
            again += 1;
        } else if is_past(LONGEST) || missing.is_some() && is_past(SOON * 3) {
            let why = missing.unwrap_or_else(|| fault!("not_over"));
            let runs: Vec<Value> = runs.iter().map(|run| json!({"url":run.url,"status":run.status})).collect();
            let why = why.with("repo", name).with("commit", &asked.ci.head);
            return Ok(why.with("passed", false).with("runs", runs).said);
        }
        sleep(poll);
    }
}

fn answer(name: &str, asked: &Asked, judged: &[(&Run, Vec<Value>)], is_with_these: bool) -> Value {
    let mut jobs = Vec::new();
    for (run, of_run) in judged {
        for job in of_run {
            let mut said = json!({"job":job["name"],"conclusion":job["conclusion"],"seconds":job["seconds"]});
            if !is_good(&job["conclusion"]) {
                said["url"] = format!("{}/job/{}", run.url, job["id"]).into();
                said["why"] = job["why"].clone();
            }
            // Null for a job that doesn't say it: such a one takes them from the lock.
            let is_silent = job["tested"].is_null() && !asked.near.is_empty() && job["conclusion"] != "skipped";
            if is_silent || !asked.is_with_its_neighbours(job) {
                said["with"] = job["tested"]["with"].clone();
            }
            jobs.push(said);
        }
    }
    let is_good = judged.iter().all(|(run, _)| is_good(&run.conclusion.as_str().into()));
    let runs: Vec<&str> = judged.iter().map(|(run, _)| run.url.as_str()).collect();
    let mut said = json!({"repo":name,"commit":asked.ci.head,"with":asked.near,"passed":is_good && is_with_these,
        "runs":runs,"jobs":jobs});
    if !is_with_these {
        // Or cancelled.
        said["error"] = "other_neighbours".into();
    }
    said
}

// The lines of a log that say why a job failed: from the first that names an error, the first and the last of them.
fn why(log: &str) -> Vec<String> {
    let clean = |line: &str| {
        let line = line.trim_start_matches('\u{feff}');
        let is_time = |word: &str| word.len() > 20 && word.starts_with("20") && word.ends_with('Z');
        let line = line.split_once(' ').filter(|(word, _)| is_time(word)).map_or(line, |(_, rest)| rest);
        let mut text = String::new();
        let mut parts = line.split('\u{1b}');
        text += parts.next().unwrap_or_default();
        parts.for_each(|part| text += part.split_once('m').map_or("", |(_, rest)| rest));
        text
    };
    let is_usual = |line: &str| {
        line.trim().is_empty()
            || line.starts_with("test ") && line.ends_with(" ... ok")
            || ["Compiling ", "Checking ", "Downloading ", "Downloaded "]
                .iter()
                .any(|word| line.trim().starts_with(word))
            || ["##[group]", "##[endgroup]", "##[start-action", "##[end-action"]
                .iter()
                .any(|word| line.starts_with(word))
            || line.contains("couldn't check if the package is yanked")
    };
    let is_reason = |line: &String| {
        ["error", "##[error]", "fatal: "].iter().any(|word| line.starts_with(word))
            || ["panicked at", "FAILED"].iter().any(|word| line.contains(word))
            // What this tool itself says.
            || line.starts_with('{') && line.contains("\"error\":\"")
    };
    let all: Vec<String> = log.lines().filter(|line| !line.contains("\u{1b}[36;1m")).map(clean).collect();
    let end = all.iter().position(|line| line.starts_with("##[error]Process completed")).unwrap_or(all.len());
    let lines: Vec<String> = all[..end].iter().filter(|line| !is_usual(line)).cloned().collect();
    let start = lines.iter().position(is_reason).unwrap_or(lines.len().saturating_sub(LINES));
    let mut shown = lines[start..].to_vec();
    if shown.len() > LINES {
        shown.drain(LINES / 4..shown.len() - LINES * 3 / 4);
    }
    let mut left = BYTES;
    for line in &mut shown {
        let end = (0..=line.len().min(left)).rev().find(|end| line.is_char_boundary(*end)).unwrap_or_default();
        line.truncate(end);
        left -= end;
    }
    shown.retain(|line| !line.is_empty());
    shown
}

// The packages of others in a lock, as the action names them.
fn packages(lock: &str) -> Result<String> {
    let quoted = |line: &str| line.split('"').nth(1).map(str::to_string);
    let mut lines = BTreeSet::new();
    for package in lock.split("[[package]]").skip(1) {
        let line = |start: &str| package.lines().find(|line| line.starts_with(start)).and_then(quoted);
        let (Some(name), Some(version), Some(source)) = (line("name = "), line("version = "), line("source = ")) else {
            continue;
        };
        // From Git come only the neighbours.
        if !source.starts_with("git+") {
            lines.insert(format!("{name} {version} {source}\n"));
        }
    }
    let file = Path::new("target").join(format!("packages-{}", std::process::id()));
    write(&file, lines.into_iter().collect::<String>())?;
    let sum = setup::sum(&file);
    fs::remove_file(file)?;
    sum
}

// The lock and the pins move with a ship, the rest has to be what was judged.
fn is_moved(path: &str) -> bool {
    path == "Cargo.lock" || path.starts_with(pin::WORKFLOWS)
}

// What the CI has said about the commits that are about to be published.
pub struct Judged(BTreeMap<PathBuf, String>);

const ACTION: &str = "kimjooyoon/formal";

// The action decides what is tested, so only one that others can see on main, or see there after this ship, is a judge.
fn is_published(pin: &str, shipped: Option<&PathBuf>, is_on_main: &dyn Fn() -> Result<bool>) -> Result<bool> {
    if pin.len() != 40 || !pin.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let is_shipped = |folder: &PathBuf| {
        let is_before = git(folder, &["merge-base", "--is-ancestor", pin, "HEAD"]).is_ok();
        is_before
            && git(folder, &["diff", "--name-only", pin, "HEAD", "--", "action.yml"]).is_ok_and(|it| it.is_empty())
    };
    Ok(shipped.is_some_and(is_shipped) || is_on_main()?)
}

fn is_on_main(pin: &str) -> Result<bool> {
    let path = format!("repos/{ACTION}/compare/{pin}...{}", rules::BASE_BRANCH);
    let said = Ci::at(ACTION, pin.into()).gh(&["api", &path, "--jq", ".status"])?;
    Ok(["ahead", "identical"].contains(&said.trim()))
}

// The verdict of the CI holds for a commit if nothing it depends on is another one now.
pub fn judged(all: &[PathBuf]) -> Result<Judged> {
    let mut folders = BTreeMap::new();
    for folder in all {
        folders.insert(package(folder)?, folder.clone());
    }
    let heads = heads(&folders)?;
    let judge = |name: &String, folder: &PathBuf| -> Result<(PathBuf, String)> {
        // The CI doesn't speak for this commit.
        let refused = |fault: Fault| {
            Err(fault.next(&["ci", "--work"]).with("repo", name).with("commit", &heads[name]).with("by", "ci"))
        };
        let changed: Vec<String> = uncommitted(folder)?.into_iter().filter(|path| !is_moved(path)).collect();
        if !changed.is_empty() {
            return refused(fault!("not_as_committed", "files": changed));
        }
        // A changed workflow would be its own judge.
        let base = format!("origin/{}", rules::BASE_BRANCH);
        let unpinned = |commit: &str| -> Result<Vec<String>> {
            Ok(workflows(folder, commit)?.into_iter().map(|(name, text)| name + "\n" + &pin::unpinned(&text)).collect())
        };
        let other = |code: Fault| {
            let without_ci = code.next(&["ship", "MESSAGE"]).with("repo", name).with("commit", &heads[name]);
            Err(without_ci.with("base", &base).with("by", "ci"))
        };
        if unpinned("HEAD")? != unpinned(&base)? {
            return other(fault!("other_workflows"));
        }
        if !git(folder, &["diff", "--name-only", &base, "HEAD", "--", "action.yml"])?.is_empty() {
            return other(fault!("other_action"));
        }
        for pin in workflows(folder, "HEAD")?.values().flat_map(|text| pin::pins(text)) {
            if !is_published(&pin, folders.get(TOOL), &|| is_on_main(&pin))? {
                return refused(fault!("unpublished_action", "action": format!("{ACTION}@{pin}")));
            }
        }
        let near = expected(folder, &heads)?;
        let asked = Asked { ci: Ci::new(folder)?, branch: None, workflows: started(folder, &heads[name])?, near };
        let runs = asked.runs()?;
        if let Some(missing) = asked.missing(&runs) {
            return refused(missing);
        }
        let mut packages = BTreeSet::new();
        for run in &runs {
            if run.status != "completed" || run.conclusion != "success" {
                let ended = [&run.status, &run.conclusion];
                return refused(fault!("run_not_passed", "run": run.url, "status": ended[0], "conclusion": ended[1]));
            }
            for job in asked.jobs(run)? {
                if job["conclusion"] == "skipped" {
                    continue;
                }
                if job["tested"].is_null() && !asked.near.is_empty() {
                    return refused(fault!("unknown_neighbours", "job": job["name"], "wanted": asked.near));
                }
                if !asked.is_with_its_neighbours(&job) {
                    let with = &job["tested"]["with"];
                    return refused(fault!("other_neighbours", "job": job["name"], "with": with, "wanted": asked.near));
                }
                packages.extend(job["tested"]["packages"].as_str().map(str::to_string));
            }
        }
        let mut packages = packages.into_iter();
        match (packages.next(), packages.next()) {
            (Some(one), None) => Ok((folder.clone(), one)),
            (None, _) => refused(fault!("silent_jobs")),
            _ => refused(fault!("different_packages")),
        }
    };
    let works = folders.iter().map(|(name, folder)| || judge(name, folder)).collect();
    Ok(Judged(side_by_side(works)?.into_iter().collect()))
}

impl Judged {
    // Once the lock is the one that is published.
    pub fn holds(&self, folder: &Path) -> Result<()> {
        let now = packages(&text_of(folder.join("Cargo.lock"))?)?;
        if self.0.get(folder) != Some(&now) {
            // Once it is committed, the CI can judge it.
            let next = ["git", "commit", "-m", "MESSAGE", "Cargo.lock"];
            return Err(fault!("other_packages", "folder": folder, "file": "Cargo.lock").then(&next));
        }
        Ok(())
    }
}

// The branch that was handed over goes with its worktree, and so do its caches. Commits that are only there stay.
pub fn forget(root: &Path, branch: &str, known: &str) -> Result<bool> {
    let there = published(root, branch)?;
    if there.is_empty() {
        return Ok(false);
    }
    if there != known && git(root, &["merge-base", "--is-ancestor", &there, known]).is_err() {
        return Err(unknown(branch, &there));
    }
    with_origin(root, &["push", "-q", "origin", "--delete", branch])?;
    if let Ok(ci) = Ci::new(root) {
        let path = format!("repos/{}/actions/caches?per_page=100&ref=refs/heads/{branch}", ci.repo);
        let kept = ci.gh(&["api", &path, "--jq", ".actions_caches[].id"]).unwrap_or_default();
        for id in kept.lines().filter(|id| id.parse::<u64>().is_ok()) {
            _ = ci.gh(&["api", "-X", "DELETE", &format!("repos/{}/actions/caches/{id}", ci.repo)]);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_run_of_this_commit_and_branch_counts() {
        let row = |id: u64, path: &str, head: &str, branch: &str| json!({"id":id,"run_attempt":1,"path":path,"status":"completed","conclusion":"success","html_url":"u","head_sha":head,"head_branch":branch});
        let rows = [
            row(9, "a.yml", "old", "work/x"),
            row(8, "a.yml", "new", "main"),
            row(3, "a.yml", "new", "work/x"),
            row(5, "a.yml", "new", "work/x"),
            row(4, "b.yml", "new", "work/x"),
        ];
        let ids = |branch| {
            newest(&rows, &BTreeSet::from(["new".to_string()]), branch).iter().map(|run| run.id).collect::<Vec<_>>()
        };
        assert_eq!(ids(Some("work/x")), [5, 4]);
        assert_eq!(ids(None), [8, 4]);
    }

    #[test]
    fn what_a_job_was_tested_with_is_read_strictly() {
        let said = tested("c0 checks 5a lines:1b deals:2c", "c0").unwrap();
        assert_eq!(said, json!({"by":"checks","packages":"5a","with":{"lines":"1b","deals":"2c"}}));
        assert_eq!(tested("c0 checks 5a", "c0").unwrap()["with"], json!({}));
        for wrong in ["", "null", "c0 checks", "c1 checks 5a", "c0 checks 5a lines"] {
            assert_eq!(tested(wrong, "c0"), None, "{wrong}");
        }
    }

    #[test]
    fn a_failure_is_told_by_the_lines_that_name_it() {
        let time = "2026-12-25T12:00:00.0000000Z ";
        let log = |lines: &[&str]| lines.iter().map(|line| format!("{time}{line}\n")).collect::<String>();
        let said = why(&log(&[
            "##[group]Run x",
            "\u{1b}[36;1mecho error\u{1b}[0m",
            "   Compiling a v1",
            "test fine ... ok",
            "test wrong ... FAILED",
            "\u{1b}[1mthread 'wrong' panicked at a.rs:1:1:\u{1b}[0m",
            "left: 1",
            " ",
            "test other ... ok",
            "##[error]Process completed with exit code 1.",
            "Post job cleanup.",
        ]));
        assert_eq!(said, ["test wrong ... FAILED", "thread 'wrong' panicked at a.rs:1:1:", "left: 1"]);
        let many: Vec<String> = (0..500).map(|n| format!("error {n} {}", "한".repeat(200))).collect();
        let said = why(&log(&many.iter().map(String::as_str).collect::<Vec<_>>()));
        assert!(said.len() <= LINES && said.iter().map(String::len).sum::<usize>() <= BYTES, "{}", said.len());
        let many: Vec<String> = (0..100).map(|n| format!("error {n}")).collect();
        let said = why(&log(&many.iter().map(String::as_str).collect::<Vec<_>>()));
        assert_eq!((said.len(), said[0].as_str(), said[LINES - 1].as_str()), (LINES, "error 0", "error 99"));
        assert_eq!(why(&log(&["a", "b"])), ["a", "b"], "without a reason the end is told");
        assert!(why("").is_empty());
        let own = r#"{"_links":{},"error":"cargo","said":"error[E1]: x"}"#;
        assert_eq!(why(&log(&["Run cargo formal test", own, "##[error]Process completed with exit code 1."])), [own]);
    }

    #[test]
    fn only_the_lock_and_the_workflows_move_with_a_ship() {
        assert!(is_moved("Cargo.lock") && is_moved(".github/workflows/check.yml"));
        assert!(!is_moved("AGENTS.md") && !is_moved("src/lib.rs") && !is_moved("fuzz/Cargo.lock"));
    }

    #[test]
    fn a_filter_counts_only_for_a_push() {
        let of = |push: &str| starts(&format!("on:\n  push:{push}\n  pull_request:\n    paths: ['b']\njobs:\n"));
        let branches = "\n    branches: [main, 'work/**']";
        let always = Some(Vec::new());
        assert_eq!(of(branches), always, "the filter of another event");
        assert_eq!(of(&format!("{branches}\n    # paths:\n    #  - a")), always);
        assert_eq!(
            of(&format!("{branches}\n    paths: &a\n      - 'a/**'\n      - b\n    tags: [c]")).unwrap(),
            ["a/**", "b"]
        );
        for unread in [
            "paths: ['a',\n      'b']",
            "paths: ['a', 'b[0-9]']",
            "paths: *b",
            "paths-ignore:\n      - a",
            "paths:\n      - a\n      - '!a/b'",
            "paths:\n      - 'a?'",
        ] {
            assert_eq!(of(&format!("{branches}\n    {unread}")), always, "{unread}");
        }
        assert_eq!((of(""), of("\n    branches: [main]"), of("\n    tags: ['v*']")), (always.clone(), None, None));
        assert_eq!((starts("on: [push]\n"), starts("on: pull_request\n")), (always, None));
        let other = "on:\n  push:\n  pull_request:\n    branches: [main]\n    paths:\n      - a\n";
        assert_eq!(starts(other), Some(Vec::new()), "what stands under the next event isn't said of a push");
        let one_line = "on:\n  push:\n    paths: &paths [a.yml, 'b/**', \"c\"]\n  pull_request:\n    paths: *paths\n";
        assert_eq!(starts(one_line), Some(["a.yml", "b/**", "c"].map(String::from).to_vec()));
        assert_eq!(starts("on:\n  push:\n    paths: [a, '!b']\n"), Some(Vec::new()), "asked for each time");
        for read in [
            "on:\n  push: # all\n",
            "on:\n- pull_request\n- push\n",
            &format!("on:\n  push:{}\n", branches.replace('\'', "\"")),
        ] {
            assert_eq!(starts(read), Some(Vec::new()), "{read}");
        }
    }

    #[test]
    fn an_action_judges_once_it_is_published() {
        let folder = crate::tests::folder("judge");
        git(&folder, &["init", "-q"]).unwrap();
        let commit = |action: &str| {
            fs::write(folder.join("action.yml"), action).unwrap();
            git(&folder, &["add", "."]).unwrap();
            let who = ["-c", "user.name=a", "-c", "user.email=a@localhost"];
            git(&folder, &[&who[..], &["commit", "-q", "--allow-empty", "-m", "a"]].concat()).unwrap();
            git(&folder, &["rev-parse", "HEAD"]).unwrap()
        };
        let [hollow, before, head, later] = ["none", "all", "all", "all"].map(commit);
        git(&folder, &["reset", "-q", "--hard", &head]).unwrap();
        let on_main = |is_there: bool| move || Ok(is_there);
        let shipped = |pin: &str| is_published(pin, Some(&folder), &on_main(false)).unwrap();
        assert!(shipped(&head) && shipped(&before));
        assert!(!shipped(&hollow), "another action than the one that is shipped");
        assert!(!shipped(&later) && !shipped(&"a".repeat(40)));
        assert!(
            is_published(&hollow, None, &on_main(true)).unwrap()
                && !is_published(&head, None, &on_main(false)).unwrap()
        );
        for branch in ["main", "cafe"] {
            assert!(!is_published(branch, None, &on_main(true)).unwrap(), "{branch} can move");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn packages_are_named_as_the_action_does() {
        let lock = "version = 4\n\n[[package]]\nname = \"b\"\nversion = \"1.0.0\"\nsource = \"registry+x\"\n\n\
            [[package]]\nname = \"lines\"\nversion = \"0.1.0\"\nsource = \"git+https://github.com/kimjooyoon/lines#1\"\n\n\
            [[package]]\nname = \"a\"\nversion = \"2.0.0\"\nsource = \"registry+x\"\n\n[[package]]\nname = \"here\"\nversion = \"0.1.0\"\n";
        let script = include_str!("../action.yml");
        let line = |start: &str| script.lines().map(str::trim).find(|line| line.starts_with(start)).unwrap();
        let folder = crate::tests::folder("packages");
        fs::write(folder.join("Cargo.lock"), lock).unwrap();
        let shell = format!("{}\n{}\necho $others", line("packages() {"), line("others=$(packages"));
        let said = std::process::Command::new("bash").current_dir(&folder).args(["-c", &shell]).output().unwrap();
        assert_eq!(packages(lock).unwrap(), String::from_utf8(said.stdout).unwrap().trim());
        fs::remove_dir_all(folder).unwrap();
    }
}
