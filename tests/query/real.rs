use std::collections::BTreeSet;

use super::*;

const REPOS: [&str; 5] = ["needs", "deals", "lines", "wtn", "wtn-vpn"];
// The others use it only to be checked.
const TOOL: &str = "formal";
const COMMITS: usize = 10;
const CASES: usize = 12;
const ROUNDS: usize = 5;
// How often a single call is asked, for a percentile of its own.
const ONE_CALL: usize = 20;
const REPEATED: [&str; 5] = [
    "map::Map<()>::build_set",
    "map::Entry::fits",
    "map::Entry::expand",
    "map::Entry::short",
    "map::short_offsets_reopen_merge_and_widen_without_losing_a_key",
];

struct Function {
    repo: &'static str,
    file: String,
    line: usize,
    name: String,
}

pub struct Workspace {
    pub root: PathBuf,
    _held: fs::File,
    pub texts: BTreeMap<(&'static str, String), String>,
}

// Clones of the sibling repositories as they are committed, so that nobody edits them meanwhile.
pub fn workspace() -> Option<Workspace> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let around = here.ancestors().find(|folder| REPOS.iter().all(|repo| folder.join(repo).join(".git").is_dir()))?;
    let root = here.join("target/workspace");
    fs::create_dir_all(root.join("cache/formal")).unwrap();
    let (mut known, mut texts) = (String::new(), BTreeMap::new());
    for repo in REPOS.into_iter().chain([TOOL]) {
        let from = if repo == TOOL { here.to_path_buf() } else { around.join(repo) };
        let to = root.join(repo);
        if !to.is_dir() {
            git(&root, &["clone", "-q", "--shared", "--no-checkout", &from.display().to_string(), repo]);
            git(&to, &["remote", "set-url", "origin", git(&from, &["remote", "get-url", "origin"]).trim()]);
        }
        git(&to, &["fetch", "-q", &from.display().to_string(), "HEAD"]);
        git(&to, &["checkout", "-q", "--force", "--detach", "FETCH_HEAD"]);
        known += &format!("{}\n", to.display());
        for file in git(&to, &["ls-files", "src", "tests"]).lines().filter(|file| repo != TOOL && file.ends_with(".rs"))
        {
            texts.insert((repo, file.to_string()), fs::read_to_string(to.join(file)).unwrap());
        }
    }
    fs::write(root.join("cache/formal/builds"), known).unwrap();
    Some(Workspace { _held: held(&root), root, texts })
}

pub fn named(line: &str) -> Option<&str> {
    let (before, rest) = line.split_once("fn ")?;
    let is_start = before.split_whitespace().all(|word| word.starts_with("pub") || ["const", "unsafe"].contains(&word));
    rest.split(['(', '<']).next().filter(|name| is_start && !name.is_empty())
}

fn accepts_dot(declaration: &str) -> bool {
    let Some((head, args)) = declaration.split_once('(') else { return true };
    if head.contains('<') {
        return true;
    }
    let Some((first, _)) = args.split_once([':', ',', ')']) else { return true };
    first.split(|c: char| !c.is_alphanumeric() && c != '_').any(|s| s == "self")
}

#[test]
fn a_named_function_without_a_receiver_is_not_a_method() {
    for signature in ["fn status(path: &Path, clock: u64)", "fn status()", "fn status(self_id: u64)"] {
        assert!(!accepts_dot(signature));
    }
    for signature in ["fn status(&mut self)", "fn status(self: &Rc<Self>)", "fn status(&self, at: usize)", "fn status("]
    {
        assert!(accepts_dot(signature));
    }
}

fn locally_bound(lines: &[&str], name: &str) -> bool {
    lines.iter().rev().take_while(|line| named(line).is_none()).any(|line| {
        let Some((binding, _)) = line.trim_start().strip_prefix("let ").and_then(|s| s.split_once('=')) else {
            return false;
        };
        binding.strip_prefix("mut ").unwrap_or(binding).trim() == name
    })
}

#[test]
fn a_local_callable_shadows_only_the_unqualified_name_in_that_function() {
    let mut lines = vec!["fn first() {", "    let find =", "        |at| true;"];
    assert!(locally_bound(&lines, "find"));
    assert!(!locally_bound(&lines, "fin"));
    lines.extend(["}", "fn second() {", "    let mut find_next=|x| x;"]);
    assert!(!locally_bound(&lines, "find"));
    assert!(locally_bound(&lines, "find_next"));
}

impl Workspace {
    pub fn open(&self) -> Session {
        Session::open(&self.root.join("wtn"), &[("XDG_CACHE_HOME", self.root.join("cache").display().to_string())])
    }

    fn functions(&self) -> Vec<Function> {
        let of = |((repo, file), text): (&(&'static str, String), &String)| {
            let lines = text.lines().enumerate().filter_map(|(at, line)| Some((at + 1, named(line)?.to_string())));
            lines.map(|(line, name)| Function { repo, file: file.clone(), line, name }).collect::<Vec<_>>()
        };
        self.texts.iter().flat_map(of).collect()
    }

    // The functions that the last commits of each repository changed.
    fn changed(&self) -> Vec<Function> {
        let mut all = Vec::new();
        for repo in REPOS {
            let folder = self.root.join(repo);
            let since = git(&folder, &["rev-list", "--first-parent", "-n", &(COMMITS + 1).to_string(), "HEAD"]);
            let diff =
                git(&folder, &["diff", "-U0", "--no-ext-diff", since.lines().last().unwrap(), "HEAD", "--", "src"]);
            let (mut file, mut seen) = (String::new(), BTreeSet::new());
            for line in diff.lines() {
                if let Some(path) = line.strip_prefix("+++ ") {
                    file = path.trim_start_matches("b/").into();
                }
                let Some(at) = line.strip_prefix("@@ ").and_then(|rest| rest.split('+').nth(1)) else { continue };
                let at: usize = at.split([',', ' ']).next().unwrap().parse().unwrap();
                let Some(text) = self.texts.get(&(repo, file.clone())) else { continue };
                let above = text.lines().take(at).enumerate().filter_map(|(at, line)| Some((at + 1, named(line)?)));
                if let Some((line, name)) = above.last()
                    && seen.len() < CASES
                    && seen.insert((file.clone(), line))
                {
                    all.push(Function { repo, file: file.clone(), line, name: name.into() });
                }
            }
        }
        all
    }

    // Functions around each textual call of a name that only one function has: (repo/file, function).
    fn callers(&self, callee: &Function) -> BTreeSet<(String, String)> {
        let name = callee.name.as_str();
        let source = &self.texts[&(callee.repo, callee.file.clone())];
        let method = accepts_dot(source.lines().nth(callee.line - 1).unwrap());
        let mut found = BTreeSet::new();
        for ((repo, file), text) in &self.texts {
            if !text.contains(name) {
                continue;
            }
            let lines: Vec<&str> = text.lines().collect();
            for (at, line) in lines.iter().enumerate() {
                let code = line.split("//").next().unwrap();
                let is_call = |(start, _): (usize, &str)| {
                    let (before, after) = (&code[..start], &code[start + name.len()..]);
                    !before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
                        && (method || !before.trim_end().ends_with('.') || before.ends_with(".."))
                        && (before.trim_end().ends_with(['.', ':']) || !locally_bound(&lines[..at], name))
                        && !before.ends_with("fn ")
                        && before.matches('"').count() % 2 == 0
                        && (after.starts_with('(') || after.starts_with("::<"))
                };
                if !code.match_indices(name).any(is_call) {
                    continue;
                }
                let depth = |line: &str| line.len() - line.trim_start().len();
                let around =
                    lines[..at].iter().rev().find_map(|above| named(above).filter(|_| depth(above) < depth(line)));
                if let Some(around) = around {
                    found.insert((format!("{repo}/{file}"), around.into()));
                }
            }
        }
        found
    }
}

fn id(session: &mut Session, one: &Function) -> Option<String> {
    let reply = session.ask(&format!("ids {}", one.name));
    let prefix = format!("{}/{}:", one.repo, one.file);
    let ids = reply.value["answer"].as_array()?.iter().filter_map(Value::as_str);
    let line = |id: &str| id.strip_prefix(&prefix)?.split_once('~')?.0.parse::<usize>().ok();
    let near = ids.filter_map(|id| Some((line(id).filter(|line| *line <= one.line)?, id)));
    near.max().map(|(_, id)| id.to_string())
}

type Questions<'a> = &'a dyn Fn(&str) -> Vec<String>;

fn times(name: &str, times: &mut [u128]) {
    measured(&format!("{name}.median"), percentile(times, 50), "us");
    measured(&format!("{name}.p95"), percentile(times, 95), "us");
}

#[test]
#[ignore = "a measurement"]
fn show_each_against_show() {
    let Some(workspace) = workspace() else { return };
    let functions = workspace.functions();
    let mut count = BTreeMap::<&str, usize>::new();
    functions.iter().for_each(|one| *count.entry(&one.name).or_default() += 1);
    let single = functions.iter().filter(|one| count[&*one.name] == 1).map(|one| &*one.name);
    let distinct: Vec<&str> = single.take(100).collect();
    assert_eq!(distinct.len(), 100);
    for (what, names) in [("repeated", REPEATED.repeat(20)), ("distinct", distinct)] {
        for call in ["show-lines", "show", "show-each"] {
            let questions: Vec<String> = match call {
                "show-lines" => names.iter().map(|name| format!("show {name}")).collect(),
                _ => vec![format!("{call} {}", names.join(" "))],
            };
            let mut session = workspace.open();
            // Answered without any index: what the process alone takes.
            let process = session.ask("phases").micros;
            let index = session.ask("show main").micros;
            let replies: Vec<Reply> = questions.iter().map(|question| session.ask(question)).collect();
            let mut best: Vec<u128> = replies.iter().map(|reply| reply.micros).collect();
            if let [question] = &questions[..] {
                best.extend((1..ONE_CALL).map(|_| session.ask(question).micros));
            } else {
                for _ in 1..ROUNDS {
                    best.iter_mut()
                        .zip(&questions)
                        .for_each(|(best, question)| *best = session.ask(question).micros.min(*best));
                }
            }
            if call == "show-each" {
                let show = session.ask(&format!("show {}", names.join(" ")));
                assert_eq!(&shown(replies[0].answer()), show.answer());
                assert!(replies[0].text.len() <= show.text.len(), "{what}: more bytes than show");
            }
            let name = format!("symbols.{what}.{call}");
            measured(&format!("{name}.bytes"), replies.iter().map(|reply| reply.text.len()).sum::<usize>(), "bytes");
            measured(&format!("{name}.process"), process, "us");
            measured(&format!("{name}.index"), index, "us");
            times(&name, &mut best);
            measured(&format!("{name}.memory"), workspace.open().memory(&questions), "KiB");
        }
        let alone = |name: &&str| {
            let start = Instant::now();
            assert!(!workspace.open().ask(&format!("show {name}")).failed());
            start.elapsed().as_micros()
        };
        times(&format!("symbols.{what}.show-processes"), &mut names.iter().step_by(5).map(alone).collect::<Vec<_>>());
    }
}

#[test]
#[ignore = "a measurement"]
fn bundles_of_real_changes() {
    let Some(workspace) = workspace() else { return };
    let functions = workspace.functions();
    let mut cases = workspace.changed();
    let watch = functions.iter().find(|one| one.name == "watch_numbered_phases").unwrap();
    cases.push(Function { repo: watch.repo, file: watch.file.clone(), line: watch.line, name: watch.name.clone() });
    let mut session = workspace.open();
    let limits = "rows=1000000 bytes=100000000";
    let (mut known, mut missing, mut compared) = (Vec::new(), Vec::new(), 0);
    for one in &cases {
        let Some(id) = id(&mut session, one) else { continue };
        let bundle = session.ask(&format!("bundle {limits} {id}")).answer().clone();
        assert_eq!(&shown(&bundle), session.ask(&format!("show {id}")).answer());
        let linked = session.ask(&format!("tests {id}")).answer()["linked"].as_array().unwrap().len();
        assert_eq!(rows(&bundle["tests"]).len(), linked, "{id}");
        let all: Vec<Row> = [rows(&bundle["users"]), rows(&bundle["tests"])].concat();
        if functions.iter().filter(|other| other.name == one.name).count() == 1 {
            for (file, caller) in workspace.callers(one) {
                compared += 1;
                let is_it = |row: &Row| row.0 == file && row.1.rsplit("::").next() == Some(&caller);
                if caller != one.name && !all.iter().any(is_it) {
                    missing.push(format!("{} in {file} {caller}", one.name));
                }
            }
        }
        known.push(id);
    }
    println!("answered real.changes found = {} of {} in {} repositories", known.len(), cases.len(), REPOS.len());
    println!("answered real.callers missing = {} of {compared}", missing.len());
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(known.len(), cases.len());
    let within = known.iter().filter(|id| !session.ask(&format!("bundle {id}")).failed()).count();
    println!("answered real.bundles within the default limits = {within} of {}", known.len());
    drop(session);

    let sequence = |id: &str| {
        let words = id.rsplit('/').next().unwrap().split(':').next().unwrap();
        vec![
            format!("find {words}"),
            format!("show {id}"),
            format!("impact {id}"),
            format!("tests {id}"),
            format!("checks {id}"),
        ]
    };
    let one = |id: &str| vec![format!("bundle {limits} {id}")];
    let ways: [(&str, Questions); 2] = [("sequence", &sequence), ("bundle", &one)];
    for (how, questions) in ways {
        let mut session = workspace.open();
        session.ask("show main");
        session.ask("find main");
        let (mut calls, mut bytes, mut best) = (0, 0, vec![u128::MAX; known.len()]);
        for round in 0..ROUNDS {
            for (id, best) in known.iter().zip(&mut best) {
                let replies: Vec<Reply> = questions(id).iter().map(|question| session.ask(question)).collect();
                *best = replies.iter().map(|reply| reply.micros).sum::<u128>().min(*best);
                if round == 0 {
                    calls += replies.len();
                    bytes += replies.iter().map(|reply| reply.text.len()).sum::<usize>();
                }
            }
        }
        measured(&format!("real.{how}.calls"), calls, "calls");
        measured(&format!("real.{how}.bytes"), bytes, "bytes");
        times(&format!("real.{how}.reused"), &mut best);
        let all: Vec<String> = known.iter().flat_map(|id| questions(id)).collect();
        measured(&format!("real.{how}.reused.memory"), workspace.open().memory(&all), "KiB");
        let few: Vec<&String> = known.iter().step_by(known.len().div_ceil(10)).collect();
        let mut best = vec![u128::MAX; few.len()];
        for _ in 0..3 {
            for (id, best) in few.iter().zip(&mut best) {
                let start = Instant::now();
                for question in questions(id) {
                    assert!(!workspace.open().ask(&question).failed());
                }
                *best = start.elapsed().as_micros().min(*best);
            }
        }
        times(&format!("real.{how}.cold"), &mut best);
        let alone = few.iter().flat_map(|id| questions(id)).map(|question| workspace.open().memory(&[question]));
        measured(&format!("real.{how}.cold.memory"), alone.max().unwrap(), "KiB");
    }
}
