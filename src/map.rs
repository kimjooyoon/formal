mod basis;
mod bundle;
mod surface;
mod verify;

use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use crate::fault::{At, Fault, fault, text_of};
use crate::{Result, builds, docs, files, git, measure, mutants, near, output, rules, ship, tracked, worktree, write};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Code,
    Test,
    Spec,
    Text,
}

struct Node {
    repo: String,
    file: String,
    lines: RangeInclusive<usize>,
    name: String,
    about: String,
    text: String,
    kind: Kind,
}

impl Node {
    fn is_function(&self) -> bool {
        self.kind == Kind::Code && self.text.lines().any(|line| function(line).is_some())
    }

    fn is_promise(&self) -> bool {
        start(&self.text).any(|line| line == "#[test]")
    }
}

#[derive(Default)]
pub struct Map {
    deferred: bool,
    nodes: Vec<Node>,
    users: Vec<BTreeSet<usize>>,
    folders: BTreeMap<String, PathBuf>,
    here: String,
    by_name: OnceLock<Vec<usize>>,
    integration: OnceLock<BTreeMap<String, BTreeSet<String>>>,
    promises: OnceLock<Vec<bool>>,
    terms: OnceLock<HashMap<String, Vec<(usize, f64)>>>,
    marks: OnceLock<bundle::Marks>,
    read: bundle::Files,
    own: Option<String>,
    spent: Spent,
}

// Microseconds since the last `phases`, and what was read and built for them.
#[derive(Default, Serialize)]
struct Spent {
    check: u64,
    sources: u64,
    index: u64,
    read: u64,
    answer: u64,
    write: u64,
    answers: u64,
    bytes: u64,
    indexed: BTreeMap<String, u64>,
}

fn micros(since: Instant) -> u64 {
    since.elapsed().as_micros() as u64
}

const SHOWN: usize = 8;
const TRIES: usize = 3;
// Some file systems keep the time of a change only this exactly.
const TICK: Duration = Duration::from_millis(10);

pub fn unused() -> Result<Value> {
    Ok(Map::load()?.without_users())
}

#[derive(Default, Eq, PartialEq, Ord, PartialOrd)]
struct Scope<'a> {
    repos: BTreeSet<&'a String>,
    measurements: BTreeMap<&'a String, BTreeSet<&'a String>>,
}

type TestLinks = BTreeMap<usize, Vec<(usize, u64)>>;

#[derive(Serialize)]
struct CommandLine<'a> {
    #[serde(skip)]
    exact: usize,
    argv: Vec<&'a str>,
    repo: &'a str,
}

struct Locations<'a> {
    nodes: &'a [Node],
    rows: Vec<(usize, usize)>,
    grouped: bool,
}

impl Serialize for Locations<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Location<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            distance: Option<usize>,
            file: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            group: Option<usize>,
            line: usize,
            name: &'a str,
            repo: &'a str,
        }
        serializer.collect_seq(self.rows.iter().map(|&(at, value)| {
            let node = &self.nodes[at];
            Location {
                distance: (!self.grouped).then_some(value),
                file: &node.file,
                group: self.grouped.then_some(value),
                line: *node.lines.start(),
                name: &node.name,
                repo: &node.repo,
            }
        }))
    }
}

#[derive(Default, Serialize)]
struct Plan<'a> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    graph_ids: Vec<String>,
    checks: Vec<CommandLine<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<BTreeSet<String>>,
    integration_files: BTreeSet<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    linked: Option<Locations<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    measurements: Option<Vec<CommandLine<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unindexed: Option<BTreeSet<String>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Answer<'a> {
    Rows(Value),
    Plan(Plan<'a>),
    Batch {
        #[serde(skip_serializing_if = "Option::is_none")]
        groups: Option<Vec<Vec<usize>>>,
        linked_counts: Vec<usize>,
        plan_ids: Vec<usize>,
        plans: Vec<Plan<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tests: Option<Locations<'a>>,
    },
    Definitions(bundle::Definitions<'a>),
    Bundle(bundle::Bundle<'a>),
    Handoff(Box<basis::Handoff<'a>>),
    Current(basis::Current),
}

impl Map {
    pub fn find(&self, words: &[&str]) -> Result<Value> {
        self.found(words, |at| self.row(at))
    }

    fn found(&self, words: &[&str], row: impl Fn(usize) -> Value) -> Result<Value> {
        let mut texts = 0;
        let found = self.search(&words.join(" ")).into_iter().filter(|at| {
            texts += usize::from(self.nodes[*at].kind == Kind::Text);
            self.nodes[*at].kind != Kind::Text || texts <= SHOWN / 4
        });
        let found: Vec<Value> = found.take(SHOWN).map(row).collect();
        if found.is_empty() { Err(fault!("nothing_found", "words": words)) } else { Ok(found.into()) }
    }

    pub fn impact(&self, name: Option<&str>) -> Result<Value> {
        let Some(name) = name else { return self.changes(&format!("origin/{}", rules::BASE_BRANCH)) };
        let from = self.called(name)?;
        let mut said = self.reach(&from);
        said["of"] = from.iter().map(|at| self.row(*at)).collect();
        Ok(said)
    }

    pub fn show(&self, names: &[&str]) -> Result<Value> {
        let all = names.iter().map(|name| self.called(name)).collect::<Result<Vec<_>>>()?;
        Ok(self.shown(all.iter().flatten()))
    }

    // Rows of REPO/FILE:LINE and the definition.
    fn shown<'a>(&self, all: impl Iterator<Item = &'a usize>) -> Value {
        all.map(|at| json!([self.place(*at), self.nodes[*at].text])).collect()
    }

    fn tests(&self, names: &[&str], compact: bool) -> Result<Plan<'_>> {
        let mut from = Vec::new();
        let mut missing = BTreeSet::new();
        for name in names {
            let hits = if bundle::is_id(name) { vec![self.identified(name)?] } else { self.matches(name) };
            if hits.is_empty() {
                missing.insert(*name);
            }
            from.extend(hits);
        }
        if !missing.is_empty() {
            return Err(no_name(missing));
        }
        from.sort_unstable();
        from.dedup();
        Ok(self.plan(Some(&from), compact))
    }

    fn pending(&mut self) -> Result<Plan<'_>> {
        let mut files = BTreeSet::new();
        let mut deleted = BTreeSet::new();
        let own = |repo: &str| self.own.as_deref().is_none_or(|own| own == repo);
        let status = self.folders.iter().filter(|(repo, _)| own(repo)).map(|(repo, folder)| {
            move || {
                let entries =
                    git(folder, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"])?;
                Ok((repo, entries))
            }
        });
        for (repo, status) in ship::side_by_side(status.collect())? {
            for entry in status.split_terminator('\0') {
                let file = entry.get(3..).ok_or(fault!("bad_git_status", "entry": entry))?;
                let path = format!("{repo}/{file}");
                if entry[..2].contains('D') {
                    deleted.insert(path.clone());
                }
                files.insert(path);
            }
        }
        let mut unindexed = files.clone();
        let mut from = Vec::new();
        if !files.is_empty() {
            let fallback = !deleted.is_empty()
                || files.iter().any(|path| {
                    path.split_once('/')
                        .is_some_and(|(_, file)| file.starts_with("tools/") || file == "spec/graph.json")
                });
            self.ensure_index(fallback)?;
            for (at, node) in self.nodes.iter().enumerate() {
                let file = format!("{}/{}", node.repo, node.file);
                if files.contains(&file) && !deleted.contains(&file) {
                    from.push(at);
                    unindexed.remove(&file);
                }
            }
        }
        if self.deferred && !files.is_empty() && unindexed.is_empty() {
            self.ensure_index(false)?;
            return self.pending();
        }
        let mut plan = self.plan(unindexed.is_empty().then_some(from.as_slice()), true);
        plan.graph_ids = crate::graph::affected(&self.folders, &files);
        plan.files = Some(files);
        plan.unindexed = Some(unindexed);
        Ok(plan)
    }

    fn plan(&self, from: Option<&[usize]>, compact: bool) -> Plan<'_> {
        let mut linked = (!compact).then(|| Locations { nodes: &self.nodes, rows: Vec::new(), grouped: false });
        let (scope, count) = self.scope(from, linked.as_mut());
        let mut plan = self.commands(&scope, linked);
        plan.linked_count = compact.then_some(count);
        plan
    }

    fn scope(&self, from: Option<&[usize]>, mut linked: Option<&mut Locations<'_>>) -> (Scope<'_>, usize) {
        let promises = self.promises.get_or_init(|| self.nodes.iter().map(Node::is_promise).collect());
        let mut count = 0;
        let mut scope = Scope::default();
        let mut record = |at: usize, distance| {
            let node = &self.nodes[at];
            scope.repos.insert(&node.repo);
            if promises[at] {
                count += 1;
                if let Some(linked) = &mut linked {
                    linked.rows.push((at, distance));
                } else if start(&node.text).any(|line| line == measure::MARK) {
                    scope.measurements.entry(&node.repo).or_default().insert(&node.name);
                }
            }
        };
        if let Some(from) = from {
            for &at in from {
                record(at, 0);
            }
            self.visit_users(from, record);
        } else {
            for at in 0..self.nodes.len() {
                record(at, 0);
            }
            scope.repos.extend(self.folders.keys());
        }
        (scope, count)
    }

    fn commands<'a>(&'a self, Scope { repos, measurements }: &Scope<'a>, linked: Option<Locations<'a>>) -> Plan<'a> {
        let files = self.integration.get_or_init(|| {
            let mut files = BTreeMap::<String, BTreeSet<String>>::new();
            for node in &self.nodes {
                if node.file.starts_with("tests/") && node.is_promise() {
                    files.entry(node.repo.clone()).or_default().insert(format!("{}/{}", node.repo, node.file));
                }
            }
            files
        });
        let integration: BTreeSet<_> = repos.iter().filter_map(|repo| files.get(*repo)).flatten().collect();
        let checks = repos.iter().map(|repo| CommandLine { exact: 0, repo, argv: verify::TESTS.to_vec() }).collect();
        let measurements = linked.is_none().then(|| {
            measurements
                .iter()
                .map(|(repo, names)| {
                    let mut argv = verify::TESTS.to_vec();
                    argv.extend(["--", "--ignored", "--exact", "--nocapture", "--test-threads=1"]);
                    argv.extend(names.iter().map(|name| name.as_str()));
                    CommandLine { exact: names.len(), repo, argv }
                })
                .collect()
        });
        Plan { checks, integration_files: integration, linked, measurements, ..Plan::default() }
    }

    fn scopes(
        &self,
        names: &[&str],
        offset: usize,
        mut links: Option<&mut TestLinks>,
    ) -> Result<Vec<(Scope<'_>, usize)>> {
        if names.len() < 8 && links.is_none() {
            return names.iter().map(|name| Ok(self.scope(Some(&self.called(name)?), None))).collect();
        }
        let mut seen = vec![0u64; self.nodes.len()];
        let mut pending = vec![0u64; self.nodes.len()];
        let mut queue = VecDeque::new();
        let mut visit = |at: usize, bits: u64, queue: &mut VecDeque<usize>, pending: &mut [u64]| {
            let fresh = bits & !seen[at];
            if fresh != 0 {
                if pending[at] == 0 {
                    queue.push_back(at);
                }
                seen[at] |= fresh;
                pending[at] |= fresh;
            }
        };
        for (i, name) in names.iter().enumerate() {
            for at in self.called(name)? {
                visit(at, 1 << i, &mut queue, &mut pending);
            }
        }
        while let Some(at) = queue.pop_front() {
            let bits = std::mem::take(&mut pending[at]);
            for &user in &self.users[at] {
                visit(user, bits, &mut queue, &mut pending);
            }
        }
        let promises = self.promises.get_or_init(|| self.nodes.iter().map(Node::is_promise).collect());
        let mut scopes: Vec<_> = names.iter().map(|_| (Scope::default(), 0)).collect();
        let mut repos = BTreeMap::<_, u64>::new();
        for (at, mut bits) in seen.into_iter().enumerate().filter(|(_, bits)| *bits != 0) {
            let node = &self.nodes[at];
            *repos.entry(&node.repo).or_default() |= bits;
            if promises[at] {
                if let Some(links) = &mut links {
                    links.entry(at).or_default().push((offset, bits));
                }
                let measured = start(&node.text).any(|line| line == measure::MARK);
                while bits != 0 {
                    let (scope, count) = &mut scopes[bits.trailing_zeros() as usize];
                    *count += 1;
                    if measured {
                        scope.measurements.entry(&node.repo).or_default().insert(&node.name);
                    }
                    bits &= bits - 1;
                }
            }
        }
        for (repo, mut bits) in repos {
            while bits != 0 {
                scopes[bits.trailing_zeros() as usize].0.repos.insert(repo);
                bits &= bits - 1;
            }
        }
        Ok(scopes)
    }

    fn checks_each(&self, names: &[&str], locations: bool) -> Result<Answer<'_>> {
        let mut unique = Vec::new();
        let mut positions = HashMap::new();
        for &name in names {
            positions.entry(name).or_insert_with(|| {
                unique.push(name);
                unique.len() - 1
            });
        }
        let mut ids = BTreeMap::new();
        let mut plans = Vec::new();
        let mut answers = Vec::with_capacity(unique.len());
        let mut links = locations.then(TestLinks::new);
        for chunk in unique.chunks(u64::BITS as usize) {
            for (scope, count) in self.scopes(chunk, answers.len(), links.as_mut())? {
                let id = match ids.entry(scope) {
                    std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        plans.push(self.commands(entry.key(), None));
                        *entry.insert(plans.len() - 1)
                    }
                };
                answers.push((id, count));
            }
        }
        let (plan_ids, linked_counts): (Vec<_>, Vec<_>) = names.iter().map(|name| answers[positions[name]]).unzip();
        let (groups, tests) = if let Some(links) = links {
            let mut inputs = vec![Vec::new(); unique.len()];
            for (i, name) in names.iter().enumerate() {
                inputs[positions[name]].push(i);
            }
            let mut groups = HashMap::new();
            let mut members = Vec::new();
            let mut tests = Vec::with_capacity(links.len());
            for (at, words) in links {
                let group = *groups.entry(words).or_insert_with_key(|words| {
                    let mut indices = Vec::new();
                    for &(offset, mut bits) in words {
                        while bits != 0 {
                            indices.extend_from_slice(&inputs[offset + bits.trailing_zeros() as usize]);
                            bits &= bits - 1;
                        }
                    }
                    indices.sort_unstable();
                    members.push(indices);
                    members.len() - 1
                });
                tests.push((at, group));
            }
            (Some(members), Some(Locations { nodes: &self.nodes, rows: tests, grouped: true }))
        } else {
            (None, None)
        };
        Ok(Answer::Batch { groups, linked_counts, plan_ids, plans, tests })
    }

    #[cfg(test)]
    fn answer(&mut self, line: &str) -> Result<Value> {
        Ok(serde_json::to_value(self.reply(line)?)?)
    }

    fn reply(&mut self, line: &str) -> Result<Answer<'_>> {
        let words: Vec<_> = line.split_whitespace().collect();
        if words.as_slice() == ["checks"] {
            return self.pending().map(Answer::Plan);
        }
        match words.as_slice() {
            ["handoff", names @ ..] => return self.handoff(names),
            ["reuse"] => return self.reuse(None),
            ["reuse", basis] => return self.reuse(Some(basis)),
            _ => {}
        }
        self.ensure_index(false)?;
        match words.as_slice() {
            ["find-ids", words @ ..] if !words.is_empty() => {
                self.found(words, |at| self.identified_row(at)).map(Answer::Rows)
            }
            ["show-each", names @ ..] if !names.is_empty() => self.show_each(names),
            ["ids", names @ ..] if !names.is_empty() => self.ids_of(names).map(Answer::Rows),
            ["bundle", args @ ..] if !args.is_empty() => self.bundle(args).map(Answer::Bundle),
            ["find", words @ ..] if !words.is_empty() => self.find(words).map(Answer::Rows),
            ["show", names @ ..] if !names.is_empty() => self.show(names).map(Answer::Rows),
            ["impact", name] => self.impact(Some(name)).map(Answer::Rows),
            [kind @ ("checks-each" | "checks-map"), names @ ..] if !names.is_empty() => {
                self.checks_each(names, *kind == "checks-map")
            }
            [kind @ ("tests" | "checks"), names @ ..] if !names.is_empty() => {
                self.tests(names, *kind == "checks").map(Answer::Plan)
            }
            _ => Err(fault!("bad_request", "request": line, "forms": FORMS)),
        }
    }

    pub fn query(&mut self, input: impl BufRead, output: impl Write) -> Result<Value> {
        #[derive(Serialize)]
        struct Good<'a> {
            answer: Answer<'a>,
        }
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Row<'a> {
            Answer(Good<'a>),
            Error(Value),
        }
        struct Stream<W> {
            sink: W,
            sent: bool,
        }
        impl<W: Write> Write for Stream<W> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.sent = true;
                self.sink.write(bytes)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                self.sink.flush()
            }
        }

        let mut output = std::io::BufWriter::with_capacity(8192, Stream { sink: output, sent: false });
        let mut recent = HashMap::<String, Vec<u8>>::new();
        for line in input.lines() {
            let line = line?;
            let key = line.trim();
            if key == "phases" {
                serde_json::to_writer(&mut output, &json!({"answer":std::mem::take(&mut self.spent)}))?;
                output.write_all(b"\n")?;
                output.flush()?;
                continue;
            }
            let start = Instant::now();
            let ready = |spent: &Spent| spent.sources + spent.index + spent.read;
            let before = ready(&self.spent);
            if self.refresh() {
                recent.clear();
            }
            self.spent.check += micros(start);
            let start = Instant::now();
            if let Some(bytes) = recent.get(key) {
                output.write_all(bytes)?;
                output.flush()?;
                self.spent.answers += 1;
                self.spent.write += micros(start);
                continue;
            }
            let row = match self.reply(key) {
                Ok(answer) => Row::Answer(Good { answer }),
                Err(fault) => Row::Error(fault.said),
            };
            let answered = micros(start);
            output.get_mut().sent = false;
            serde_json::to_writer(&mut output, &row)?;
            output.write_all(b"\n")?;
            if !output.get_ref().sent
                && key.len() <= 1024
                && matches!(
                    row,
                    Row::Answer(Good { answer: Answer::Plan(Plan { files: None, .. }) | Answer::Batch { .. } })
                )
            {
                if recent.len() == 32 {
                    recent.clear();
                }
                recent.insert(key.to_owned(), output.buffer().to_vec());
            }
            output.flush()?;
            self.spent.answers += 1;
            self.spent.answer += answered.saturating_sub(ready(&self.spent) - before);
            self.spent.write += micros(start) - answered;
        }
        Ok(Value::Null)
    }

    fn without_users(&self) -> Value {
        let (mut unused, mut only_tested) = (Vec::new(), Vec::new());
        for (at, node) in self.nodes.iter().enumerate().filter(|(_, node)| node.kind == Kind::Code) {
            let users = self.users[at].iter().filter(|user| **user != at).map(|user| self.nodes[*user].kind);
            let kinds: BTreeSet<Kind> = users.collect();
            let is_start = ["main", "is_empty"].iter().any(|name| node.name.ends_with(name)) || node.file == "build.rs";
            if !is_start && !kinds.contains(&Kind::Code) {
                let to = if kinds.contains(&Kind::Test) { &mut only_tested } else { &mut unused };
                to.push(self.row(at));
            }
        }
        json!({"unused":unused,"only_tested":only_tested})
    }

    fn matches(&self, name: &str) -> Vec<usize> {
        fn leaf(name: &str) -> &str {
            name.rsplit([':', '.']).next().unwrap_or(name)
        }

        let key = |at: usize| leaf(&self.nodes[at].name);
        let sorted = self.by_name.get_or_init(|| {
            let mut ids = (0..self.nodes.len()).collect::<Vec<_>>();
            ids.sort_by_cached_key(|&at| key(at));
            ids
        });
        let last = leaf(name);
        let start = sorted.partition_point(|&at| key(at) < last);
        sorted[start..]
            .iter()
            .copied()
            .take_while(|&at| key(at) == last)
            .filter(|&at| {
                let node = &self.nodes[at];
                let matches = |path: &str| {
                    path.strip_suffix(name)
                        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with("::") || prefix.ends_with('.'))
                };
                matches(&node.name)
                    || (matches!(node.kind, Kind::Code | Kind::Test)
                        && name.contains("::")
                        && !name.contains('<')
                        && node.name.contains('<')
                        && unqualified_generics(&node.name).is_some_and(|path| matches(&path)))
            })
            .collect()
    }

    fn called(&self, name: &str) -> Result<Vec<usize>> {
        if bundle::is_id(name) {
            return Ok(vec![self.identified(name)?]);
        }
        let found = self.matches(name);
        if found.is_empty() { Err(no_name([name])) } else { Ok(found) }
    }

    pub fn workspace() -> Result<Self> {
        let here = Path::new(".").canonicalize()?;
        Self::beside(here, worktree::main_checkout()?.canonicalize()?, builds::known()?)
    }

    // A worktree stands in for its main checkout, whose siblings are its own.
    fn beside(here: PathBuf, main: PathBuf, known: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let around = main.parent().ok_or(fault!("no_folder"))?;
        let near = known.into_iter().filter(|path| path.parent() == Some(around) && *path != main);
        let mut folders: BTreeMap<_, _> =
            near.filter(|path| path.join(".git").is_dir()).map(|path| (called(&path), path)).collect();
        let own = (here != main).then(|| called(&here));
        folders.insert(called(&here), here);
        Ok(Self { folders, own, deferred: true, ..Self::default() })
    }

    pub fn load() -> Result<Self> {
        let mut map = Self::workspace()?;
        map.ensure_index(false)?;
        Ok(map)
    }

    // What was read before an edit is read again when it is needed.
    fn refresh(&mut self) -> bool {
        let stale = !self.read.are_fresh();
        if stale {
            let Self { folders, own, spent, .. } = std::mem::take(self);
            *self = Self { folders, own, spent, deferred: true, ..Self::default() };
        }
        stale
    }

    fn ensure_index(&mut self, summary: bool) -> Result<()> {
        for _ in 0..TRIES {
            let start = SystemTime::now() - TICK;
            if !self.read_index(summary)? || self.read.are_before(start) {
                return Ok(());
            }
            self.refresh();
        }
        Err(fault!("sources_change", "tries": TRIES))
    }

    fn read_index(&mut self, summary: bool) -> Result<bool> {
        let missing = self.deferred && (!summary || self.nodes.is_empty());
        if missing {
            let here = Path::new(".").canonicalize()?;
            let folders: Vec<_> = self.folders.values().cloned().collect();
            let start = Instant::now();
            let sources = seen_sources(&folders)?;
            self.spent.sources += micros(start);
            let start = Instant::now();
            let indexes =
                ship::side_by_side(folders.iter().map(|folder| || index(folder, &sources, summary)).collect())?;
            self.spent.index += micros(start);
            let (mut files, start) = (Vec::new(), Instant::now());
            for (folder, (file, built)) in folders.iter().zip(indexes) {
                self.spent.bytes += file.metadata()?.len();
                self.spent.indexed.extend(built.map(|time| (called(folder), time)));
                files.push(file);
            }
            let mut map = Self::read(&here, &folders, files, summary)?;
            let code = ship::side_by_side(folders.iter().map(|folder| || tracked(folder)).collect())?;
            for (folder, files) in folders.iter().zip(code) {
                let is_code = |file: &&String| [".rs", ".toml", ".lock"].iter().any(|end| file.ends_with(end));
                for file in files.iter().filter(is_code) {
                    let path = folder.join(file);
                    // Every build changes the root folder.
                    if file.contains('/') { map.read.note(&path) } else { map.read.note_file(&path) }
                }
            }
            self.spent.read += micros(start);
            *self = Self { own: self.own.take(), spent: std::mem::take(&mut self.spent), ..map };
        }
        Ok(missing)
    }

    fn read(here: &Path, folders: &[PathBuf], indexes: Vec<fs::File>, summary: bool) -> Result<Self> {
        let mut map = Self { deferred: summary, here: called(here), ..Self::default() };
        let (mut ids, mut uses) = (HashMap::new(), Uses::new());
        assert_eq!(folders.len(), indexes.len());
        for (folder, file) in folders.iter().zip(indexes) {
            let repo = called(folder);
            map.folders.insert(repo.clone(), folder.clone());
            map.code(&repo, folder, std::io::BufReader::new(file), &mut ids, &mut uses)?;
        }
        for folder in folders {
            let repo = called(folder);
            map.specs(&repo, folder, &mut ids, &mut uses)?;
        }
        if summary {
            return Ok(map);
        }
        map.users = vec![BTreeSet::new(); map.nodes.len()];
        for (used, users) in uses {
            let whole = || ids.get(used.split_once('\0')?.1);
            if let Some(used) = ids.get(&used).or_else(whole) {
                map.users[*used].extend(users);
            }
        }
        map.through_traits(&ids);
        Ok(map)
    }

    fn add(&mut self, node: Node) -> usize {
        self.by_name.take();
        self.integration.take();
        self.promises.take();
        self.marks.take();
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn code(
        &mut self,
        repo: &str,
        folder: &Path,
        mut index: impl BufRead,
        ids: &mut Ids,
        uses: &mut Uses,
    ) -> Result<()> {
        let executable = |name: &str| format!("{repo} bin {name}");
        let mut document = Vec::new();
        while next_document(&mut index, &mut document)? {
            let of = |wanted: u64| fields(&document).filter(move |(field, _)| *field == wanted).map(|(_, bytes)| bytes);
            let file = String::from_utf8_lossy(of(1).next().unwrap_or_default()).into_owned();
            let path = folder.join(&file);
            if file.starts_with("tools/") || !path.is_file() {
                continue;
            }
            self.read.note(&path);
            let text = text_of(path)?;
            let lines: Vec<&str> = text.lines().collect();
            let mut definitions = Vec::new();
            let mut references = Vec::new();
            for found in of(2).filter_map(Occurrence::read) {
                if found.is_definition {
                    definitions.push((found.symbol, found.inside));
                } else if !self.deferred {
                    references.push((found.symbol, found.line, found.column));
                }
            }
            let binary = match file.as_str() {
                "src/main.rs" => Some(repo),
                path => path
                    .strip_prefix("src/bin/")
                    .and_then(|p| p.strip_suffix("/main.rs").or_else(|| p.strip_suffix(".rs")))
                    .filter(|name| !name.contains('/')),
            };
            let mut aliases = HashMap::new();
            if ["tests/", "examples/"]
                .iter()
                .any(|prefix| file.strip_prefix(prefix).is_some_and(|path| !path.contains('/')))
            {
                for (symbol, _) in &definitions {
                    if let Some((package, rest)) = symbol.split_once(' ')
                        && let Some((_, item)) = rest.split_once(' ')
                    {
                        aliases.insert(symbol.clone(), format!("{package} {file} {item}"));
                    }
                }
            }
            let mut parts = file.split('/');
            let target = match (parts.next(), parts.next(), parts.next()) {
                (Some("tests"), Some(name), Some(_)) => Some(format!("tests/{name}")),
                (Some("src"), Some("bin"), Some(entry)) => match parts.next() {
                    Some(_) => Some(format!("src/bin/{entry}")),
                    None => entry.strip_suffix(".rs").map(|name| format!("src/bin/{name}")),
                },
                _ => None,
            };
            let target = target.filter(|root| {
                folder.join(root).join("main.rs").is_file()
                    || root.starts_with("src/bin/") && folder.join(format!("{root}.rs")).is_file()
            });
            let local = |symbol| match (&target, aliases.get(&symbol)) {
                (Some(target), _) => Cow::Owned(format!("{target}\0{symbol}")),
                (_, Some(alias)) => Cow::Borrowed(alias.as_str()),
                _ => symbol,
            };
            let before = self.nodes.len();
            let mut owners = if self.deferred { Vec::new() } else { vec![None; lines.len() + 1] };
            for (symbol, inside) in definitions {
                let Some(inside) = inside else { continue };
                let symbol = local(symbol);
                if symbol.ends_with('/') {
                    continue;
                }
                if inside.is_empty() || !(1..=lines.len()).contains(inside.start()) {
                    continue;
                }
                let above = lines[..inside.start() - 1].iter().rev().take_while(|line| is_above(line.trim()));
                let whole = inside.start() - above.count()..=*inside.end();
                let source = &lines[whole.start() - 1..*whole.end().min(&lines.len())];
                if self.deferred {
                    let header = source.iter().map(|s| s.trim()).take_while(|s| is_above(s));
                    let test = header.clone().any(|s| s == "#[test]");
                    if test || self.nodes.len() == before {
                        self.add(Node {
                            repo: repo.into(),
                            file: file.clone(),
                            lines: whole,
                            name: if test { shown(&symbol) } else { String::new() },
                            text: if test { header.collect::<Vec<_>>().join("\n") } else { String::new() },
                            about: String::new(),
                            kind: if test { Kind::Test } else { Kind::Code },
                        });
                    }
                    continue;
                }
                let text = source.join("\n");
                let about = start(&text).filter_map(|line| line.strip_prefix("///")).map(str::trim);
                let about = about.collect::<Vec<_>>().join(" ");
                let name = shown(&symbol);
                let is_test = start(&text).any(|line| line == "#[test]")
                    || name.contains("tests::")
                    || file.starts_with("tests/");
                let at = self.add(Node {
                    repo: repo.into(),
                    file: file.clone(),
                    lines: whole.clone(),
                    name,
                    about,
                    text,
                    kind: if is_test { Kind::Test } else { Kind::Code },
                });
                ids.entry(symbol.into_owned()).or_insert(at);
                if self.nodes[at].name == "main"
                    && let Some(name) = binary
                {
                    ids.insert(executable(name), at);
                }
                mark_owner(&mut owners, whole, at);
            }
            for (symbol, line, column) in references {
                if let Some(&Some((_, user))) = owners.get(line) {
                    let symbol = local(symbol);
                    if file.starts_with("tests/")
                        && symbol.ends_with(" macros/builtin/env!")
                        && let Some(line) = lines.get(line - 1)
                        && let Some(call) = line.get(column..)
                        && let Some(arg) = call.strip_prefix("env!").and_then(|s| s.trim_start().strip_prefix('('))
                        && let Some(name) = arg
                            .trim_start()
                            .strip_prefix("\"CARGO_BIN_EXE_")
                            .and_then(|s| s.split_once('"').map(|(name, _)| name))
                    {
                        uses.entry(executable(name)).or_default().push(user);
                    } else if let Some(users) = uses.get_mut(symbol.as_ref()) {
                        if users.last() != Some(&user) {
                            users.push(user);
                        }
                    } else {
                        uses.insert(symbol.into_owned(), vec![user]);
                    }
                }
            }
        }
        Ok(())
    }

    fn specs(&mut self, repo: &str, folder: &Path, ids: &mut Ids, uses: &mut Uses) -> Result<()> {
        let root = folder.join(docs::SPECS);
        if !root.is_dir() {
            return Ok(());
        }
        let (from, mut modules) = (self.nodes.len(), Vec::new());
        for path in files(&root, "antt")? {
            let module = path.rsplit('/').next().unwrap_or(&path).trim_end_matches(".antt").to_string();
            let file = format!("{}/{module}.antt", docs::SPECS);
            self.read.note(Path::new(&path));
            let text = text_of(&path)?;
            let mut document = None;
            let mut start = 1;
            for part in text.split("\n\n") {
                let lines: Vec<&str> = part.lines().collect();
                let first = lines.iter().position(|line| !line.starts_with("--"));
                let mut add = |name: String, lines: RangeInclusive<usize>, text: &str, kind| {
                    modules.push(module.clone());
                    let about = text.lines().map_while(|line| line.strip_prefix("--")).map(str::trim);
                    let about = about.collect::<Vec<_>>().join(" ");
                    self.add(Node {
                        repo: repo.into(),
                        file: file.clone(),
                        lines,
                        name,
                        about,
                        text: text.into(),
                        kind,
                    })
                };
                if let Some(header) = part.lines().find_map(|line| line.strip_prefix("--@doc ")) {
                    document = header.split(' ').next().map(str::to_string);
                }
                let end = start + lines.len().max(1) - 1;
                if let Some(name) = first.and_then(|at| defined(lines[at])) {
                    let at = add(format!("{module}.{name}"), start..=end, part, Kind::Spec);
                    ids.insert(format!("{repo} {module}.{name}"), at);
                    let constant = format!("{} 0.1.0 rules/{}.", repo, name.to_uppercase());
                    if let Some(constant) = ids.get(&constant) {
                        uses.entry(format!("{repo} {module}.{name}")).or_default().push(*constant);
                    }
                } else if let (None, Some(document)) = (first, &document) {
                    if document.ends_with(".md") {
                        add(document.clone(), start..=end, part, Kind::Text);
                    } else {
                        for (at, line) in lines.iter().enumerate() {
                            let record = line.trim_start_matches("--").trim();
                            if let Some((name, _)) = record.split_once(" by ").filter(|_| !record.starts_with('#')) {
                                add(name.into(), start + at..=start + at, line, Kind::Text);
                            }
                        }
                    }
                }
                start += part.matches('\n').count() + 2;
            }
        }
        for (at, module) in modules.into_iter().enumerate() {
            let node = &self.nodes[from + at];
            let text = &node.text;
            for word in text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.') {
                let word = word.trim_matches('.');

                if word.contains('.') {
                    uses.entry(format!("{repo} {word}")).or_default().push(from + at);
                } else if node.kind == Kind::Spec {
                    uses.entry(format!("{repo} {module}.{word}")).or_default().push(from + at);
                }
            }
        }
        Ok(())
    }

    fn through_traits(&mut self, ids: &Ids) {
        let mut methods: HashMap<&str, Vec<usize>> = HashMap::new();
        for (symbol, &at) in ids {
            let tail = symbol.rsplit(['/', ' ']).next().unwrap();
            if tail.contains('#') {
                methods.entry(tail).or_default().push(at);
            }
        }
        for (symbol, at) in ids {
            let Some((before, rest)) = symbol.split_once("impl#[") else { continue };
            let Some((of, rest)) = rest.split_once("][") else { continue };
            let Some((name, method)) = rest.rsplit_once(']') else { continue };
            let plain = |name: &str| name.trim_matches('`').split('<').next().unwrap_or_default().to_string();
            let ends = format!("{}#{method}", plain(name));
            if let Some(callers) = methods.get(ends.as_str()) {
                self.users[*at].extend(callers);
            } else if let Some(&kind) = ids.get(&format!("{before}{}#", plain(of))) {
                self.users[*at].insert(kind);
            }
        }
    }

    fn place(&self, at: usize) -> String {
        let node = &self.nodes[at];
        format!("{}/{}:{}", node.repo, node.file, node.lines.start())
    }

    fn row(&self, at: usize) -> Value {
        self.row_as(at, self.place(at))
    }

    // Where it is, its name, and what it says of itself.
    fn row_as(&self, at: usize, place: String) -> Value {
        let node = &self.nodes[at];
        let about = if node.about.is_empty() { &node.text } else { &node.about };
        let about = about.lines().find(|line| !line.starts_with("#[")).unwrap_or_default().trim();
        let about = about.split_inclusive(". ").next().unwrap_or_default();
        let about: String = about.chars().take(110).collect();
        let about = about.trim().trim_start_matches("--@doc ").trim_start_matches("-- ");
        let (name, about) = (&node.name, about.strip_prefix(&*node.name).unwrap_or(about).trim());
        json!([place, name, about])
    }

    fn all_users(&self, from: &[usize]) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        self.visit_users(from, |at, far| found.push((at, far)));
        found
    }

    fn visit_users(&self, from: &[usize], mut visit: impl FnMut(usize, usize)) {
        let mut seen = vec![false; self.nodes.len()];
        for &at in from {
            seen[at] = true;
        }
        let mut next: VecDeque<(usize, usize)> = from.iter().map(|at| (*at, 0)).collect();
        while let Some((at, far)) = next.pop_front() {
            for user in self.users[at].iter().filter(|user| !std::mem::replace(&mut seen[**user], true)) {
                visit(*user, far + 1);
                next.push_back((*user, far + 1));
            }
        }
    }

    pub fn around(&self, file: &str, line: usize) -> Option<RangeInclusive<usize>> {
        let is_around = |node: &&Node| node.repo == self.here && node.file == file && node.lines.contains(&line);
        let around = self.nodes.iter().filter(is_around).map(|node| node.lines.clone());
        around.min_by_key(|lines| lines.end() - lines.start())
    }

    // Of each kind, how much of which repositories it reaches, and what is next to it: of tests the nearest.
    fn reach(&self, from: &[usize]) -> Value {
        let users = self.all_users(from);
        let mut said = json!({});
        for (kind, what) in
            [(Kind::Code, "code"), (Kind::Spec, "proofs"), (Kind::Text, "documents"), (Kind::Test, "tests")]
        {
            let of: Vec<_> = users
                .iter()
                .filter(|(at, _)| {
                    let node = &self.nodes[*at];
                    node.kind == kind && (kind != Kind::Test || node.is_promise())
                })
                .collect();
            let near: Vec<&str> = of
                .iter()
                .filter(|(_, far)| kind == Kind::Test || *far == 1)
                .map(|(at, _)| &*self.nodes[*at].name)
                .collect();
            if of.is_empty() {
                continue;
            }
            let mut repos = BTreeMap::new();
            of.iter().for_each(|(at, _)| *repos.entry(&*self.nodes[*at].repo).or_insert(0) += 1);
            said[what] = json!({"repos":repos,"near":few(&near)});
        }
        let is_one = |node: &&Node| node.kind == Kind::Test && node.text.contains(measure::MARK);
        let measured = users.iter().map(|(at, _)| &self.nodes[*at]).filter(is_one);
        let measured: Vec<_> = measured.map(|node| [&node.repo, &node.name]).collect();
        if !measured.is_empty() {
            // `cargo formal measure NAME` there compares with before.
            said["measured"] = few(&measured);
        }
        said
    }

    fn changes(&self, published: &str) -> Result<Value> {
        let (mut changed, mut gone) = (Vec::new(), Vec::new());
        for (repo, folder) in &self.folders {
            for (file, hunks) in mutants::changed(folder, published, &["src", "tests", docs::SPECS])? {
                let touches = |lines: &RangeInclusive<usize>| {
                    hunks.iter().any(|(from, count)| match count {
                        0 => lines.contains(from) && from < lines.end(),
                        _ => from <= lines.end() && from + count > *lines.start(),
                    })
                };
                let here = (0..self.nodes.len()).filter(|at| {
                    let node = &self.nodes[*at];
                    node.repo == *repo && node.file == file && touches(&node.lines)
                });
                changed.extend(here);
            }
            let diff = git(folder, &["diff", "-U0", "--no-ext-diff", published, "--", "src", "tests"])?;
            let names = |sign: &str| -> BTreeSet<String> {
                diff.lines().filter_map(|line| line.strip_prefix(sign).and_then(function)).map(str::to_string).collect()
            };
            gone.extend(names("-").difference(&names("+")).cloned());
        }
        let holds = |at: &usize| {
            let node = &self.nodes[*at];
            let is_in = |other: &&usize| {
                let other = &self.nodes[**other];
                other.repo == node.repo
                    && other.file == node.file
                    && other.lines != node.lines
                    && node.lines.contains(other.lines.start())
                    && node.lines.contains(other.lines.end())
            };
            changed.iter().any(|other| is_in(&other))
        };
        let changed: Vec<usize> = changed.iter().copied().filter(|at| !holds(at)).collect();
        let (tests, code): (Vec<usize>, Vec<usize>) =
            changed.iter().partition(|at| self.nodes[**at].kind == Kind::Test);
        if code.is_empty() && tests.is_empty() && gone.is_empty() {
            return Ok(json!({}));
        }
        let tests: Vec<usize> = tests.into_iter().filter(|at| self.nodes[*at].is_promise()).collect();
        let names = |list: &[usize]| few(&list.iter().map(|at| &*self.nodes[*at].name).collect::<Vec<_>>());
        let mut said = self.reach(&code);
        said["changed"] = names(&code);
        let is_tested = |at: &usize| self.all_users(&[*at]).iter().any(|(user, _)| self.nodes[*user].is_promise());
        let free: Vec<usize> =
            code.iter().copied().filter(|at| self.nodes[*at].is_function() && !is_tested(at)).collect();
        for (what, list) in [
            ("untested", names(&free)),
            // Tests that are new or others now.
            ("promises", names(&tests)),
            ("gone", few(&gone)),
        ] {
            if list != json!([]) {
                said[what] = list;
            }
        }
        Ok(said)
    }

    fn search(&self, words: &str) -> Vec<usize> {
        let wanted: BTreeSet<_> = split(words).collect();
        let terms = self.terms.get_or_init(|| {
            let mut terms: HashMap<String, Vec<(usize, f64)>> = HashMap::new();
            let mut lengths = vec![0usize; self.nodes.len()];
            for (at, node) in self.nodes.iter().enumerate() {
                for (text, weight) in [(&node.name, 6), (&node.about, 3), (&node.text, 1)] {
                    for word in split(text) {
                        lengths[at] += usize::from(weight == 1);
                        let hits = match terms.get_mut(word.as_ref()) {
                            Some(hits) => hits,
                            None => terms.entry(word.into_owned()).or_default(),
                        };
                        if let Some((last, count)) = hits.last_mut()
                            && *last == at
                        {
                            *count += weight as f64;
                        } else {
                            hits.push((at, weight as f64));
                        }
                    }
                }
            }
            for hits in terms.values_mut() {
                for (at, count) in hits {
                    *count /= *count + 1.0 + lengths[*at] as f64 / 60.0;
                }
            }
            terms
        });
        let mut scores = vec![0.0; self.nodes.len()];
        let mut found = Vec::new();
        for hits in wanted.iter().filter_map(|word| terms.get(word.as_ref())) {
            let rare = (self.nodes.len() as f64 / (1.0 + hits.len() as f64)).ln().max(0.1);
            for &(at, frequency) in hits {
                if scores[at] == 0.0 {
                    found.push(at);
                }
                scores[at] += frequency * rare;
            }
        }
        if found.len() < 2 {
            return found;
        }
        let mut whole = scores.clone();
        for &used in &found {
            for &user in &self.users[used] {
                if scores[user] > 0.0 {
                    whole[used] = f64::max(whole[used], scores[used] + 0.2 * scores[user]);
                    whole[user] = f64::max(whole[user], scores[user] + 0.2 * scores[used]);
                }
            }
        }
        found.sort_unstable_by(|a, b| whole[*b].total_cmp(&whole[*a]).then_with(|| a.cmp(b)));
        found
    }
}

fn called(folder: &Path) -> String {
    let around = folder.parent().filter(|around| around.ends_with(rules::WORKTREE_FOLDER));
    let folder = around.and_then(Path::parent).unwrap_or(folder);
    folder.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

type Ids = HashMap<String, usize>;
type Uses = HashMap<String, Vec<usize>>;

// The first, and how many are cut.
fn few(names: &[impl Serialize]) -> Value {
    let mut few: Vec<Value> = names.iter().take(SHOWN).map(|name| json!(name)).collect();
    if names.len() > SHOWN {
        few.push(json!({"cut":names.len() - SHOWN}));
    }
    few.into()
}

fn no_name<'a>(names: impl IntoIterator<Item = &'a str>) -> Fault {
    fault!("no_name", "names": names.into_iter().collect::<Vec<_>>()).next(&["find", "WORDS"])
}

const FORMS: [&str; 14] = [
    "find WORDS",
    "find-ids WORDS",
    "ids NAME..",
    "show NAME..",
    "show-each NAME..",
    "bundle [rows=N] [bytes=N] [have=ID].. NAME..",
    "impact NAME",
    "tests NAME..",
    "checks-each NAME..",
    "checks-map NAME..",
    "checks [NAME..]",
    "handoff [NAME..]",
    "reuse [BASIS]",
    "phases",
];

fn is_above(line: &str) -> bool {
    line.starts_with("//") || line.starts_with("#[")
}

fn start(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).take_while(|line| is_above(line))
}

fn defined(line: &str) -> Option<&str> {
    let line = line.strip_prefix("abbrev ").unwrap_or(line);
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let line = ["record ", "data "].iter().find_map(|word| line.strip_prefix(word)).unwrap_or(line);
    let (name, _) = line.split_once(" : ")?;
    Some(name.split(' ').next().unwrap_or(name)).filter(|name| !name.is_empty())
}

fn function(line: &str) -> Option<&str> {
    let (before, rest) = line.split_once("fn ")?;
    let is_start = before.trim().split(' ').all(|word| ["", "pub", "const", "unsafe", "pub(crate)"].contains(&word));
    rest.split(['(', '<']).next().filter(|_| is_start)
}

fn split(text: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let words = text.split(|c: char| !c.is_alphanumeric()).flat_map(|word| {
        let mut rest = word;
        std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let mut lower = false;
            let end = rest
                .char_indices()
                .find_map(|(i, c)| {
                    let start = lower && c.is_uppercase();
                    lower = c.is_lowercase();
                    start.then_some(i)
                })
                .unwrap_or(rest.len());
            let (part, tail) = rest.split_at(end);
            rest = tail;
            Some(part)
        })
    });
    words.filter(|word| word.len() > 1 && !["the", "of", "is", "it", "to", "in", "and", "an"].contains(word)).map(
        |word| {
            let mut word = if word.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
                Cow::Borrowed(word)
            } else {
                Cow::Owned(word.to_lowercase())
            };
            if let Some(len) = ["ing", "es", "ed", "s", "e"]
                .iter()
                .find_map(|end| word.strip_suffix(end))
                .filter(|s| s.len() > 2)
                .map(str::len)
            {
                match &mut word {
                    Cow::Borrowed(s) => *s = &s[..len],
                    Cow::Owned(s) => s.truncate(len),
                }
            }
            word
        },
    )
}

fn unqualified_generics(path: &str) -> Option<String> {
    let mut plain = String::new();
    let mut depth = 0usize;
    for (at, ch) in path.char_indices() {
        match ch {
            '<' if depth == 0 && (plain.is_empty() || plain.ends_with("::")) => return None,
            '<' => depth += 1,
            '>' if !path[..at].ends_with('-') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && !path[at + 1..].starts_with("::") {
                    return None;
                }
            }
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
    }
    (depth == 0).then_some(plain)
}

fn shown(symbol: &str) -> String {
    let name = symbol.splitn(3, ' ').nth(2).unwrap_or(symbol).replace("impl#", "").replace("().", "");
    let parts = name.split(['/', '#', '[', ']', '`']).filter(|part| !part.is_empty());
    parts.collect::<Vec<_>>().join("::").trim_end_matches('.').to_string()
}

const INDEX: &str = "target/map.scip";
const INDEXED: &str = "target/map.state";
const PREVIOUS: &str = "target/map.previous.scip";
const PREVIOUS_STATE: &str = "target/map.previous.state";
const SETTINGS: &str = "target/map.json";

struct Seen {
    own: near::Sources,
    by_others: near::Sources,
}

impl Seen {
    fn from(&self, folder: &Path) -> near::Sources {
        let mut seen = self.by_others.clone();
        seen.insert(folder.into(), self.own[folder].clone());
        seen
    }
}

// Each repository, and what an index of another one can depend on of it. The tool is used only by `tools/`, which
// is in no index.
fn seen_sources(folders: &[PathBuf]) -> Result<Seen> {
    let own = near::sources(folders)?;
    let mut used = BTreeSet::new();
    for folder in folders {
        used.extend(ship::sources(&text_of(folder.join("Cargo.lock"))?).into_keys());
    }
    let others = own.iter().filter(|(_, (name, _))| used.contains(name));
    let of = |(folder, (name, code)): (&PathBuf, &(String, String))| {
        let seen = if name == ship::TOOL { String::new() } else { surface::of(folder, code)? };
        Ok((folder.clone(), (name.clone(), seen)))
    };
    let by_others = ship::side_by_side(others.map(|one| move || of(one)).collect())?.into_iter().collect();
    Ok(Seen { own, by_others })
}

// A worktree without an index takes that of its main checkout, if the code is the same.
fn taken(folder: &Path, state: &str, to: &str) -> Option<()> {
    let main = folder.parent().filter(|around| around.ends_with(rules::WORKTREE_FOLDER))?.parent()?;
    let lock = fs::File::open(main.join("target/.cargo-map-lock")).ok()?;
    lock.try_lock().ok()?;
    let pairs = [(INDEXED, INDEX), (PREVIOUS_STATE, PREVIOUS)];
    let is_it = |(key, _): &&(&str, &str)| fs::read_to_string(main.join(key)).is_ok_and(|kept| kept == state);
    let (_, data) = pairs.iter().find(is_it)?;
    fs::copy(main.join(data), folder.join(to)).ok().map(|_| ())
}

// The index, and the time it took if it had to be built.
fn index(folder: &Path, sources: &Seen, summary: bool) -> Result<(fs::File, Option<u64>)> {
    let (settings, state) = near::seen(folder, &sources.from(folder))?;
    let mut built = None;
    let file = index_for(folder, &state, summary, |path| {
        if taken(folder, &state, path).is_some() {
            return Ok(());
        }
        let start = Instant::now();
        let mut config: serde_json::Value = serde_json::from_str(&settings)?;
        if summary {
            config["cargo"]["noDeps"] = true.into();
            config["cargo"]["sysroot"] = serde_json::Value::Null;
        }
        write(&folder.join(SETTINGS), config.to_string())?;
        let args = ["scip", ".", "--output", path, "--config-path", SETTINGS];
        let run = output(Command::new("rust-analyzer").current_dir(folder).args(args));
        run.map_err(|mut fault| {
            let last = fault.said["said"].as_str().and_then(|said| said.lines().last()).map(str::trim);
            fault.said["said"] = last.into();
            fault.then(&["rustup", "component", "add", "rust-analyzer"])
        })
        .at("folder", folder)?;
        let folders: Vec<_> = sources.own.keys().cloned().collect();
        if near::seen(folder, &seen_sources(&folders)?.from(folder))? != (settings, state.clone()) {
            return Err(fault!("sources_changed", "folder": folder));
        }
        built = Some(micros(start));
        Ok(())
    })?;
    Ok((file, built))
}

fn index_for(folder: &Path, state: &str, summary: bool, build: impl FnOnce(&str) -> Result<()>) -> Result<fs::File> {
    fs::create_dir_all(folder.join("target"))?;
    let lock =
        fs::File::options().write(true).create(true).truncate(false).open(folder.join("target/.cargo-map-lock"))?;
    lock.lock()?;
    let matches = |key: &str, data: &str| {
        fs::read_to_string(folder.join(key)).is_ok_and(|old| old == state) && folder.join(data).is_file()
    };
    if matches(INDEXED, INDEX) {
        return Ok(fs::File::open(folder.join(INDEX))?);
    }
    let restore = matches(PREVIOUS_STATE, PREVIOUS);
    let (key, data) = if summary {
        if restore {
            return Ok(fs::File::open(folder.join(PREVIOUS))?);
        }
        let pair = ("target/map.checks.state", "target/map.checks.scip");
        if matches(pair.0, pair.1) {
            return Ok(fs::File::open(folder.join(pair.1))?);
        }
        pair
    } else {
        (INDEXED, INDEX)
    };
    let indexed = folder.join(key);
    let file = folder.join(data);
    let name = format!("target/map-{}.scip", std::process::id());
    let next = folder.join(&name);
    let remove = |path: &Path| match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    remove(&next)?;
    let previous = folder.join(PREVIOUS);
    let previous_state = folder.join(PREVIOUS_STATE);
    if restore {
        fs::rename(&previous, &next)?;
    } else if let Err(error) = build(&name) {
        remove(&next)?;
        return Err(error);
    }
    let ready = fs::File::open(&next)?;
    if !summary && indexed.is_file() && file.is_file() {
        remove(&previous_state)?;
        fs::rename(&file, previous)?;
        fs::rename(&indexed, previous_state)?;
    } else {
        remove(&indexed)?;
    }
    fs::rename(&next, file)?;
    fs::write(&next, state)?;
    fs::rename(next, indexed)?;
    Ok(ready)
}

fn mark_owner(owners: &mut [Option<(usize, usize)>], lines: RangeInclusive<usize>, at: usize) {
    if lines.is_empty() {
        return;
    }
    let width = lines.end() - lines.start();
    for owner in owners.iter_mut().skip(*lines.start()).take(width.saturating_add(1)) {
        if owner.is_none_or(|(old, _)| width < old) {
            *owner = Some((width, at));
        }
    }
}

struct Occurrence<'a> {
    symbol: Cow<'a, str>,
    line: usize,
    column: usize,
    is_definition: bool,
    inside: Option<RangeInclusive<usize>>,
}

impl<'a> Occurrence<'a> {
    fn read(bytes: &'a [u8]) -> Option<Self> {
        let mut parts = [None; 8];
        for (key, bytes) in fields(bytes) {
            if let Some(part) = parts.get_mut(key as usize) {
                part.get_or_insert(bytes);
            }
        }
        let symbol = String::from_utf8_lossy(parts[2]?.strip_prefix(b"rust-analyzer cargo ")?);
        let mut range = parts[1]?;
        let roles = parts[3].and_then(|mut bytes| number(&mut bytes)).unwrap_or(0);
        let line = |bytes: &mut &[u8]| usize::try_from(number(bytes)?).ok()?.checked_add(1);
        let inside = parts[7].and_then(|mut bytes| {
            let first = line(&mut bytes)?;
            number(&mut bytes)?;
            let third = line(&mut bytes)?;
            let last = if bytes.is_empty() {
                first
            } else {
                number(&mut bytes)?;
                third
            };
            Some(first..=last)
        });
        Some(Self {
            symbol,
            line: line(&mut range)?,
            column: usize::try_from(number(&mut range)?).ok()?,
            is_definition: roles & 1 == 1,
            inside,
        })
    }
}

fn next_document(input: &mut impl BufRead, document: &mut Vec<u8>) -> std::io::Result<bool> {
    fn header(input: &mut impl BufRead) -> std::io::Result<Option<u64>> {
        let mut bytes = [0; 10];
        for i in 0..bytes.len() {
            if input.read(&mut bytes[i..=i])? == 0 {
                return Ok(None);
            }
            if bytes[i] < 128 {
                return Ok(number(&mut &bytes[..=i]));
            }
        }
        Ok(None)
    }
    while let Some(key) = header(input)? {
        let Some(size) = header(input)? else { break };
        match key & 7 {
            0 => continue,
            2 if key >> 3 == 2 => {
                document.clear();
                input.take(size).read_to_end(document)?;
                return Ok(document.len() as u64 == size);
            }
            2 => {
                std::io::copy(&mut input.take(size), &mut std::io::sink())?;
            }
            _ => break,
        }
    }
    Ok(false)
}

fn fields(mut bytes: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    std::iter::from_fn(move || {
        let key = number(&mut bytes)?;
        let start = bytes;
        let size = match key & 7 {
            0 => {
                number(&mut bytes)?;
                start.len() - bytes.len()
            }
            2 => {
                let size = usize::try_from(number(&mut bytes)?).ok()?;
                let (field, rest) = bytes.split_at_checked(size)?;
                bytes = rest;
                return Some((key >> 3, field));
            }
            _ => return None,
        };
        Some((key >> 3, &start[..size]))
    })
}

fn number(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for at in 0..10 {
        let byte = *bytes.get(at)?;
        if at == 9 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << (7 * at);
        if byte < 128 {
            *bytes = &bytes[at + 1..];
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn cached_index(folder: &Path, state: &str, build: impl FnOnce(&str) -> Result<()>) -> Result<fs::File> {
        index_for(folder, state, false, build)
    }

    #[test]
    fn check_indexes_cannot_replace_call_edges_or_displace_full_snapshots() {
        let folder = crate::tests::folder("summary-index");
        let read = |key: &str, summary: bool, build: Option<&str>| {
            let mut file = index_for(&folder, key, summary, |path| {
                Ok(fs::write(folder.join(path), build.expect("unexpected rebuild"))?)
            })
            .unwrap();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            text
        };
        assert_eq!(read("a", true, Some("headers")), "headers");
        assert_eq!(read("a", true, None), "headers");
        assert_eq!(read("a", false, Some("full-a")), "full-a");
        assert_eq!(read("a", true, None), "full-a");
        assert_eq!(read("b", false, Some("full-b")), "full-b");
        assert_eq!(read("c", true, Some("heads-c")), "heads-c");
        assert_eq!(read("a", true, None), "full-a");
        assert_eq!(read("b", false, None), "full-b");
        assert!(index_for(&folder, "d", true, |_| Err("failed".into())).is_err());
        assert_eq!(read("c", true, None), "heads-c");
        assert_eq!(read("a", false, None), "full-a");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn parallel_index_readers_build_once_and_keep_their_open_snapshot() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let folder = crate::tests::folder("index-readers");
        let gate = Barrier::new(8);
        let builds = AtomicUsize::new(0);
        let work = || {
            gate.wait();
            cached_index(&folder, "first", |path| {
                builds.fetch_add(1, Ordering::SeqCst);
                Ok(fs::write(folder.join(path), "one")?)
            })
        };
        let readers = ship::side_by_side(vec![&work; 8]).unwrap();
        assert_eq!(builds.load(Ordering::SeqCst), 1);
        let mut latest = cached_index(&folder, "second", |path| Ok(fs::write(folder.join(path), "two")?)).unwrap();
        for mut reader in readers {
            let mut bytes = String::new();
            reader.read_to_string(&mut bytes).unwrap();
            assert_eq!(bytes, "one");
        }
        let mut bytes = String::new();
        latest.read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "two");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn reverting_edits_promotes_the_matching_index_and_evicts_the_oldest() {
        let folder = crate::tests::folder("index-revert");
        let mut builds = Vec::new();
        for state in ["a", "b", "a", "c", "a", "b"] {
            let mut index = cached_index(&folder, state, |path| {
                builds.push(state);
                Ok(fs::write(folder.join(path), format!("index {state}"))?)
            })
            .unwrap();
            let mut text = String::new();
            index.read_to_string(&mut text).unwrap();
            assert_eq!(text, format!("index {state}"));
            assert_eq!(fs::read_to_string(folder.join(INDEXED)).unwrap(), state);
            assert_eq!(fs::read_to_string(folder.join(INDEX)).unwrap(), text);
        }
        assert_eq!(builds, ["a", "b", "c", "b"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn failed_build_keeps_both_indexes_and_incomplete_pairs_are_never_reused() {
        let folder = crate::tests::folder("index-pairs");
        let write = |state: &str| cached_index(&folder, state, |path| Ok(fs::write(folder.join(path), state)?));
        write("a").unwrap();
        write("b").unwrap();
        assert!(cached_index(&folder, "c", |_| Err("failed".into())).is_err());
        for state in ["a", "b"] {
            cached_index(&folder, state, |_| panic!("lost {state}")).unwrap();
        }
        fs::remove_file(folder.join(PREVIOUS)).unwrap();
        assert!(cached_index(&folder, "a", |_| Err("missing data".into())).is_err());
        write("a").unwrap();
        assert_eq!(fs::read_to_string(folder.join(INDEX)).unwrap(), "a");
        fs::remove_file(folder.join(PREVIOUS_STATE)).unwrap();
        assert!(cached_index(&folder, "b", |_| Err("missing key".into())).is_err());
        write("b").unwrap();
        assert_eq!(fs::read_to_string(folder.join(INDEX)).unwrap(), "b");
        assert_eq!(fs::read_to_string(folder.join(PREVIOUS)).unwrap(), "a");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn failed_or_missing_index_output_never_poison_the_previous_snapshot() {
        let folder = crate::tests::folder("index-retry");
        let save = |path: &str| Ok(fs::write(folder.join(path), "complete")?);
        cached_index(&folder, "good", save).unwrap();
        assert!(
            cached_index(&folder, "changed", |path| {
                fs::write(folder.join(path), "partial")?;
                Err("cancelled".into())
            })
            .is_err()
        );
        assert!(cached_index(&folder, "changed", |_| Ok(())).is_err());
        cached_index(&folder, "good", |_| panic!("lost the previous index")).unwrap();
        assert_eq!(fs::read_to_string(folder.join(INDEX)).unwrap(), "complete");
        fs::remove_file(folder.join(INDEX)).unwrap();
        cached_index(&folder, "good", save).unwrap();
        assert_eq!(fs::read_to_string(folder.join(INDEX)).unwrap(), "complete");
        fs::remove_dir_all(folder).unwrap();
    }

    fn node(name: &str, about: &str, kind: Kind) -> Node {
        let (name, about) = (name.to_string(), about.to_string());
        Node { repo: "here".into(), file: "src/lib.rs".into(), lines: 1..=1, text: about.clone(), name, about, kind }
    }

    fn small() -> Map {
        let nodes = vec![
            node("ledger::fee", "What is kept of a payment.", Kind::Code),
            node("ledger::pay", "Gives tokens to somebody.", Kind::Code),
            node("market::sell", "A product for tokens.", Kind::Code),
            node("tests::selling", "", Kind::Test),
            node("ledger::alone", "", Kind::Code),
        ];
        let users = [&[1][..], &[2, 3], &[], &[], &[]].map(|users| users.iter().copied().collect());
        Map { nodes, users: users.into(), ..Map::default() }
    }

    #[test]
    fn trait_methods_link_every_matching_definition_or_the_type() {
        let mut map = small();
        map.users.iter_mut().for_each(BTreeSet::clear);
        let ids = Ids::from([
            ("a impl#[Box<T>][Read<T>]get().".into(), 0),
            ("b other/Read#get().".into(), 1),
            ("c Read#get().".into(), 2),
            ("a impl#[Box<T>][Write]put().".into(), 3),
            ("a Box#".into(), 4),
        ]);
        map.through_traits(&ids);
        assert_eq!(map.users[0], BTreeSet::from([1, 2]));
        assert_eq!(map.users[3], BTreeSet::from([4]));
    }

    #[test]
    fn a_change_reaches_also_what_uses_it_through_others() {
        assert_eq!(small().all_users(&[0]), [(1, 1), (2, 2), (3, 2)]);
        assert!(small().all_users(&[4]).is_empty());
    }

    #[test]
    fn names_count_more_than_what_is_said() {
        assert_eq!(small().search("who pays")[0], 1);
        assert_eq!(small().search("payments kept")[0], 0);
        assert!(small().search("weather").is_empty());
    }

    #[test]
    fn names_are_read_as_people_write_them() {
        assert_eq!(shown("deals 0.1.0 ledger/impl#[Ledger]purse()."), "ledger::Ledger::purse");
        assert_eq!(shown("deals 0.1.0 ledger/impl#[Ledger][Document]add()."), "ledger::Ledger::Document::add");
        assert_eq!(split("JudgeWindow pays_the judges").collect::<Vec<_>>(), ["judg", "window", "pay", "judg"]);
        assert_eq!(defined("abbrev pub window : ℕ"), Some("window"));
        assert_eq!(function("    pub fn fee<T>(amount: u64) {"), Some("fee"));
        assert_eq!(function("// a fn that"), None);
    }

    #[test]
    fn an_index_that_is_cut_off_is_read_as_far_as_it_goes() {
        let bytes = [8, 172, 2, 18, 2, b'a', b'b', 18, 9, 1];
        let found: Vec<(u64, &[u8])> = fields(&bytes).collect();
        assert_eq!(found, [(1, &[172, 2][..]), (2, b"ab")]);
        assert_eq!(number(&mut &[172u8, 2][..]), Some(300));
        assert_eq!(number(&mut &[255u8; 12][..]), None);
    }

    #[test]
    fn streamed_documents_preserve_order_across_boundaries_and_drop_incomplete_records() {
        let data = [
            field(1, b"metadata"),
            vec![32, 172, 2],
            field(2, b"one"),
            field(3, &[7; 1024]),
            field(2, b"two"),
            vec![18, 4, 1],
        ]
        .concat();
        for capacity in [1, 2, 3, 16, 1024] {
            let mut reader = std::io::BufReader::with_capacity(capacity, data.as_slice());
            let mut doc = Vec::new();
            for expected in [b"one", b"two"] {
                assert!(next_document(&mut reader, &mut doc).unwrap());
                assert_eq!(&doc, expected);
            }
            assert!(!next_document(&mut reader, &mut doc).unwrap());
        }
        for invalid in [vec![18, 128], vec![18, 255, 255, 255, 255, 255, 255, 255, 255, 255, 2]] {
            assert!(!next_document(&mut invalid.as_slice(), &mut Vec::new()).unwrap());
        }
    }

    #[test]
    fn occurrence_ranges_accept_both_line_formats_and_reject_overflow() {
        let symbol = field(2, b"rust-analyzer cargo formal 0.1.0 map/query().");
        for (span, expected) in [(&[5, 2, 8][..], 6..=6), (&[5, 2, 8, 1][..], 6..=9)] {
            let row = [field(7, span), vec![24, 1], symbol.clone(), field(1, &[5, 3, 7])].concat();
            let item = Occurrence::read(&row).unwrap();
            assert_eq!((item.line, item.column, item.is_definition, item.inside), (6, 3, true, Some(expected)));
        }
        let huge = [vec![255; 9], vec![1, 0]].concat();
        assert!(Occurrence::read(&[symbol, field(1, &huge)].concat()).is_none());
    }

    const LOWER: &str = "/// What is kept.
pub fn fee(n: u64) -> u64 {
    n * RATE
}

pub trait Shown {
    fn show(&self) -> String;
}

pub fn old() {
}
";
    const UPPER: &str = "pub struct Shop;

impl Shown for Shop {
    fn show(&self) -> String {
        fee(1).to_string()
    }
}

pub fn page(what: &dyn Shown) -> String {
    what.show()
}

#[test]
fn a_page_shows_the_fee() {
    page(&Shop);
}
";
    const SPEC: &str = "mod Money
--@rust src/rules.rs

-- Of every token.
abbrev pub rate : ℕ
rate = 5

pub it_is_small : rate ≤ 9
it_is_small = omega

--@doc README.md 10
-- Keeps {{value Money.rate}}.

--@doc plan.needs 10
-- # A plan.
-- problem high by ann \"Money.rate is high\"
";

    fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
        [&[number << 3 | 2, bytes.len() as u8 & 127 | 128, (bytes.len() >> 7) as u8], bytes].concat()
    }

    fn indexed(file: &str, text: &str, all: &[(&str, &str, bool)]) -> Vec<u8> {
        let lines: Vec<&str> = text.lines().collect();
        let mut document = field(1, file.as_bytes());
        for (symbol, on, is_definition) in all {
            let at = lines.iter().position(|line| line.contains(on)).unwrap();
            let mut occurrence = [
                field(1, &[at as u8, lines[at].find(on).unwrap() as u8, 1]),
                field(2, format!("rust-analyzer cargo {symbol}").as_bytes()),
            ]
            .concat();
            if *is_definition {
                let end = " ".repeat(lines[at].len() - lines[at].trim_start().len()) + "}";
                let last = if lines[at].ends_with('{') { (at..).find(|at| lines[*at] == end).unwrap() } else { at };
                occurrence.extend([24, 1]);
                occurrence.extend(field(7, &[at as u8, 0, last as u8, 1]));
            }
            document.extend(field(2, &occurrence));
        }
        field(2, &document)
    }

    pub fn example(name: &str) -> (PathBuf, Map) {
        let around = crate::tests::folder(&format!("map-{name}"));
        let folders = ["lower", "upper"].map(|name| around.join(name));
        let write = |path: PathBuf, bytes: &[u8]| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        };
        let rules = "pub const RATE: u64 = 5;\n";
        let [fee, rate, shown, show] =
            ["fee().", "rules/RATE.", "Shown#", "Shown#show()."].map(|n| format!("lower 0.1.0 {n}"));
        let lower = [
            (&*fee, "pub fn fee", true),
            (&*rate, "n * RATE", false),
            (&*shown, "trait Shown", true),
            (&*show, "fn show", true),
            ("lower 0.1.0 old().", "fn old", true),
        ];
        let upper = [
            ("upper 0.1.0 Shop#", "struct Shop", true),
            ("upper 0.1.0 impl#[Shop][Shown]show().", "fn show", true),
            (&*fee, "fee(1)", false),
            ("upper 0.1.0 page().", "fn page", true),
            (&*shown, "fn page", false),
            (&*show, "what.show()", false),
            ("upper 0.1.0 a_page_shows_the_fee().", "fn a_page", true),
            ("upper 0.1.0 page().", "page(&Shop)", false),
        ];
        let index = [indexed("src/lib.rs", LOWER, &lower), indexed("src/rules.rs", rules, &[(&*rate, "RATE", true)])];
        write(folders[0].join("src/lib.rs"), LOWER.as_bytes());
        write(folders[0].join("src/rules.rs"), rules.as_bytes());
        write(folders[0].join("spec/antt/src/Money.antt"), SPEC.as_bytes());
        write(folders[0].join(INDEX), &index.concat());
        write(folders[1].join("src/lib.rs"), UPPER.as_bytes());
        write(folders[1].join(INDEX), &indexed("src/lib.rs", UPPER, &upper));
        let map = Map::read(
            &folders[1],
            &folders,
            folders.iter().map(|p| fs::File::open(p.join(INDEX)).unwrap()).collect(),
            false,
        )
        .unwrap();
        (around, map)
    }

    #[test]
    fn line_owners_match_the_first_smallest_enclosing_definition() {
        let spans = [3..=14, 2..=15, 4..=8, 7..=11, 4..=8, 6..=6, 1..=1, 15..=19, RangeInclusive::new(9, 4)];
        for start in 0..spans.len() {
            let mut owners = vec![None; 17];
            let order: Vec<_> = spans.iter().cycle().skip(start).take(spans.len()).collect();
            for (at, &span) in order.iter().enumerate() {
                mark_owner(&mut owners, span.clone(), at);
                for (line, owner) in owners.iter().enumerate() {
                    let expected = order[..=at]
                        .iter()
                        .enumerate()
                        .filter(|(_, range)| range.contains(&line))
                        .min_by_key(|(_, range)| range.end() - range.start())
                        .map(|(i, _)| i);
                    assert_eq!(owner.map(|(_, i)| i), expected);
                }
            }
        }
    }

    #[test]
    fn forward_references_stay_local_across_test_files() {
        let (around, _) = example("forward");
        let folder = around.join("upper");
        fs::create_dir_all(folder.join("tests")).unwrap();
        let mut index = Vec::new();
        for name in ["first", "second"] {
            let path = format!("tests/{name}.rs");
            let text = format!("#[test]\nfn {name}() {{ helper(); helper(); }}\nfn helper() {{}}");
            fs::write(folder.join(&path), &text).unwrap();
            let helper = "upper 0.1.0 helper().";
            index.extend(indexed(
                &path,
                &text,
                &[
                    (helper, "helper();", false),
                    (helper, "helper();", false),
                    (&format!("upper 0.1.0 {name}()."), &format!("fn {name}"), true),
                    (helper, "fn helper", true),
                ],
            ));
        }
        let mut map = Map::default();
        let mut ids = Ids::new();
        let mut uses = Uses::new();
        map.code("upper", &folder, index.as_slice(), &mut ids, &mut uses).unwrap();
        for name in ["first", "second"] {
            let key = format!("upper tests/{name}.rs helper().");
            assert_eq!(map.nodes[ids[&key]].file, format!("tests/{name}.rs"));
            assert_eq!(uses[&key].len(), 1);
            assert_eq!(map.nodes[uses[&key][0]].name, name);
        }
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn a_test_crate_of_several_files_keeps_its_own_names() {
        let (around, _) = example("crate");
        let folder = around.join("upper");
        fs::create_dir_all(folder.join("tests/deep")).unwrap();
        let mut index = fs::read(folder.join(INDEX)).unwrap();
        let [page, deep, more] = ["page().", "deep().", "more/more()."].map(|name| format!("upper 0.1.0 {name}"));
        let shop = "upper 0.1.0 Shop#";
        for (file, text, all) in [
            (
                "main.rs",
                "fn page() {}\nfn deep() { page() }",
                vec![(&*page, "fn page", true), (&*deep, "fn deep", true), (&*page, "page() }", false)],
            ),
            (
                "more.rs",
                "fn more() { page(Shop) }",
                vec![(&*more, "fn more", true), (&*page, "page(", false), (shop, "Shop", false)],
            ),
        ] {
            let file = format!("tests/deep/{file}");
            fs::write(folder.join(&file), text).unwrap();
            index.extend(indexed(&file, text, &all));
        }
        fs::write(folder.join(INDEX), index).unwrap();
        let file = fs::File::open(folder.join(INDEX)).unwrap();
        let map = Map::read(&folder, std::slice::from_ref(&folder), vec![file], false).unwrap();
        let users = |file: &str, name: &str| -> Vec<&str> {
            let at = map.nodes.iter().position(|node| node.file == file && node.name == name).unwrap();
            map.users[at].iter().map(|user| &*map.nodes[*user].name).collect()
        };
        assert_eq!(users("tests/deep/main.rs", "page"), ["deep", "more::more"]);
        assert_eq!(users("src/lib.rs", "page"), ["a_page_shows_the_fee"]);
        assert_eq!(users("src/lib.rs", "Shop"), ["more::more"]);
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn binary_modules_link_to_their_root_without_crossing_targets() {
        let (around, _) = example("binary-modules");
        let folder = around.join("upper");
        let mut index = fs::read(folder.join(INDEX)).unwrap();
        let [page, child, shop] = ["page().", "nested/use_it().", "Shop#"].map(|item| format!("upper 0.1.0 {item}"));
        for (name, root) in [("first", "src/bin/first.rs"), ("second", "src/bin/second/main.rs")] {
            let child_file = format!("src/bin/{name}/nested.rs");
            fs::create_dir_all(folder.join(&child_file).parent().unwrap()).unwrap();
            let a = "fn use_it() { page(Shop) }";
            let b = "fn page() {}\nfn call() { use_it(); }";
            fs::write(folder.join(&child_file), a).unwrap();
            fs::write(folder.join(root), b).unwrap();
            index.extend(indexed(
                &child_file,
                a,
                &[(&child, "fn use_it", true), (&page, "page(", false), (&shop, "Shop", false)],
            ));
            index.extend(indexed(
                root,
                b,
                &[(&page, "fn page", true), ("upper 0.1.0 call().", "fn call", true), (&child, "use_it(", false)],
            ));
        }
        fs::write(folder.join(INDEX), index).unwrap();
        let file = fs::File::open(folder.join(INDEX)).unwrap();
        let map = Map::read(&folder, std::slice::from_ref(&folder), vec![file], false).unwrap();
        let users = |file: &str, name: &str| {
            let at = map.nodes.iter().position(|n| n.file == file && n.name == name).unwrap();
            map.users[at].iter().map(|&i| map.nodes[i].file.as_str()).collect::<Vec<_>>()
        };
        for (file, child) in
            [("src/bin/first.rs", "src/bin/first/nested.rs"), ("src/bin/second/main.rs", "src/bin/second/nested.rs")]
        {
            assert_eq!(users(file, "page"), [child]);
            assert_eq!(users(child, "nested::use_it"), [file]);
            assert!(users("src/lib.rs", "Shop").contains(&child));
        }
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn executable_references_link_only_their_own_tests() {
        let (around, _) = example("spawn");
        let folder = around.join("upper");
        let mut index = Vec::new();
        let mut add = |path: &str, text: &str, symbols: &[(&str, &str, bool)]| {
            let file = folder.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
            index.extend(indexed(path, text, symbols));
        };
        let main = "upper 0.1.0 main().";
        let run = "upper 0.1.0 run().";
        let env = "core library macros/builtin/env!";
        let program = "fn run() {}\nfn main() { run() }";
        let symbols = [(main, "fn main", true), (run, "fn run", true), (run, "run() }", false)];
        add("examples/other.rs", program, &symbols);
        add("src/bin/my-tool.rs", program, &symbols);
        add("src/main.rs", program, &symbols);
        add(
            "tests/cli.rs",
            r#"const TOOL: &str = env!("CARGO_BIN_EXE_my-tool");
#[test]
fn spawn() { start(TOOL) }
#[test]
fn direct() { start(env!("CARGO_BIN_EXE_upper")) }
#[test]
fn unrelated() { /* env!("CARGO_BIN_EXE_my-tool") */ }"#,
            &[
                ("upper 0.1.0 TOOL.", "const TOOL", true),
                (env, "env!(\"CARGO_BIN_EXE_my-tool", false),
                ("upper 0.1.0 spawn().", "fn spawn", true),
                ("upper 0.1.0 TOOL.", "start(TOOL)", false),
                ("upper 0.1.0 direct().", "fn direct", true),
                (env, "env!(\"CARGO_BIN_EXE_upper", false),
                ("upper 0.1.0 unrelated().", "fn unrelated", true),
            ],
        );
        fs::write(folder.join(INDEX), index).unwrap();
        let map =
            Map::read(&folder, std::slice::from_ref(&folder), vec![fs::File::open(folder.join(INDEX)).unwrap()], false)
                .unwrap();
        let tests = |file: &str| {
            let run = map.nodes.iter().position(|n| n.file == file && n.name == "run").unwrap();
            map.all_users(&[run])
                .into_iter()
                .filter(|(i, _)| map.nodes[*i].is_promise())
                .map(|(i, d)| (map.nodes[i].name.as_str(), d))
                .collect::<Vec<_>>()
        };
        assert_eq!(tests("src/bin/my-tool.rs"), [("spawn", 3)]);
        assert_eq!(tests("src/main.rs"), [("direct", 2)]);
        assert!(tests("examples/other.rs").is_empty());
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn a_session_preserves_results_and_recovers_from_bad_questions() {
        let (around, mut map) = example("query");
        let mut external = node("cli_check", "#[test]\nfn cli_check() {}", Kind::Test);
        external.file = "tests/cli.rs".into();
        external.repo = "upper".into();
        map.add(external);
        map.users.push(BTreeSet::new());
        let mut out = Vec::new();
        let requests = "find payment fee\nshow missing\nimpact fee\ntests Money.rate\nship no\nshow fee page\nfind payment fee\ntests old\n";
        map.query(requests.as_bytes(), &mut out).unwrap();
        let rows: Vec<Value> =
            String::from_utf8(out).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0]["answer"], map.find(&["payment", "fee"]).unwrap());
        assert!(rows[1]["error"].is_string());
        assert_eq!(rows[2]["answer"], map.impact(Some("fee")).unwrap());
        let tests = &rows[3]["answer"];
        assert_eq!(tests["linked"][0]["name"], "a_page_shows_the_fee");
        assert_eq!(tests["linked"][0]["distance"], 6);
        assert_eq!(tests["integration_files"], json!(["upper/tests/cli.rs"]));
        assert!(rows[4]["error"].is_string());
        assert_eq!(rows[5]["answer"], map.show(&["fee", "page"]).unwrap());
        assert_eq!(rows[0], rows[6]);
        assert_eq!(rows[7]["answer"]["linked"], json!([]));
        assert_eq!(rows[7]["answer"]["integration_files"], json!([]));
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn wire_rows_keep_distances_groups_and_omitted_fields_distinct() {
        let mut map = small();
        map.nodes[3].text = "#[test]\nfn selling() {}".into();
        let mut bytes = Vec::new();
        map.query(&b"tests fee\nchecks-map pay fee pay\nchecks-each sell\n"[..], &mut bytes).unwrap();
        let check = r#"{"argv":["cargo","test","--locked","--workspace","--all-targets"],"repo":"here"}"#;
        let expected = [
            r#"{"answer":{"checks":[CHECK],"integration_files":[],"linked":[{"distance":2,"file":"src/lib.rs","line":1,"name":"tests::selling","repo":"here"}]}}"#,
            r#"{"answer":{"groups":[[0,1,2]],"linked_counts":[1,1,1],"plan_ids":[0,0,0],"plans":[{"checks":[CHECK],"integration_files":[],"measurements":[]}],"tests":[{"file":"src/lib.rs","group":0,"line":1,"name":"tests::selling","repo":"here"}]}}"#,
            r#"{"answer":{"linked_counts":[0],"plan_ids":[0],"plans":[{"checks":[CHECK],"integration_files":[],"measurements":[]}]}}"#,
            "",
        ].join("\n").replace("CHECK",check);
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
    }

    #[test]
    fn large_query_rows_flush_individually_and_preserve_escaping() {
        #[derive(Default)]
        struct Sink {
            bytes: Vec<u8>,
            ends: Vec<usize>,
        }
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let n = bytes.len().min(127);
                self.bytes.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.ends.push(self.bytes.len());
                Ok(())
            }
        }
        let mut map = small();
        map.nodes[3].text = "#[test]\nfn selling() {}".into();
        map.nodes[3].file = "한글\n\"path\\".repeat(2000);
        let mut sink = Sink::default();
        let mut expected = Vec::new();
        let mut ends = Vec::new();
        let questions = "checks-map fee pay fee\nshow absent\ntests fee\nchecks-each fee pay\nchecks-map fee pay fee\ntests fee\nchecks-each fee pay";
        for question in questions.lines() {
            let value = match map.answer(question) {
                Ok(answer) => json!({"answer":answer}),
                Err(fault) => fault.said,
            };
            expected.extend_from_slice(value.to_string().as_bytes());
            expected.push(b'\n');
            ends.push(expected.len());
        }
        assert!(ends[0] > 16384);
        map.query(questions.as_bytes(), &mut sink).unwrap();
        assert_eq!(sink.ends, ends);
        assert!(sink.bytes == expected);
    }

    #[test]
    fn fallback_keeps_all_tests_and_upgrades_for_named_queries() {
        let (around, _) = example("fallback-summary");
        let folders = ["lower", "upper"].map(|name| around.join(name));
        let extra = format!("#[test]\n{}\nfn rate() {{}}\nfn helper() {{}}", measure::MARK);
        let integration = "tests/price.rs";
        fs::create_dir_all(folders[1].join("tests")).unwrap();
        fs::write(folders[1].join(integration), &extra).unwrap();
        let mut index = fs::read(folders[1].join(INDEX)).unwrap();
        index.extend(indexed(
            integration,
            &extra,
            &[("upper 0.1.0 rate().", "fn rate", true), ("upper 0.1.0 helper().", "fn helper", true)],
        ));
        fs::write(folders[1].join(INDEX), index).unwrap();
        for folder in &folders {
            git(folder, &["init", "-q"]).unwrap();
            git(folder, &["remote", "add", "origin", &format!("https://example.org/{}", called(folder))]).unwrap();
            fs::write(folder.join("Cargo.lock"), "").unwrap();
            fs::write(folder.join(".gitignore"), "/target/\n").unwrap();
            git(folder, &["add", "."]).unwrap();
            git(folder, &["-c", "user.name=test", "-c", "user.email=test@localhost", "commit", "-qm", "base"]).unwrap();
        }
        let marker = folders[0].join("spec/graph.json");
        fs::write(&marker, "{}").unwrap();
        fs::write(folders[0].join("src/lib.rs"), format!("{LOWER}\n")).unwrap();
        let sources = near::sources(&folders).unwrap();
        for folder in &folders {
            fs::write(folder.join(INDEXED), near::seen(folder, &sources).unwrap().1).unwrap();
        }
        let mut full = Map::read(
            &folders[1],
            &folders,
            folders.iter().map(|p| fs::File::open(p.join(INDEX)).unwrap()).collect(),
            false,
        )
        .unwrap();
        let mut lazy = Map { folders: full.folders.clone(), deferred: true, ..Default::default() };
        let expected = full.answer("checks").unwrap();
        assert_eq!(expected["unindexed"], json!(["lower/spec/graph.json"]));
        assert_eq!(expected["integration_files"], json!(["upper/tests/price.rs"]));
        assert_eq!(expected["measurements"].as_array().unwrap().len(), 1);
        assert_eq!(lazy.answer("checks").unwrap(), expected);
        assert!(lazy.deferred && lazy.users.is_empty() && lazy.nodes.len() < full.nodes.len());
        assert_eq!(lazy.answer("checks").unwrap(), expected);
        fs::remove_file(marker).unwrap();
        assert_eq!(lazy.answer("checks").unwrap(), full.answer("checks").unwrap());
        assert!(!lazy.deferred);
        assert_eq!(lazy.answer("checks fee").unwrap(), full.answer("checks fee").unwrap());
        assert_eq!(lazy.answer("show fee").unwrap(), full.answer("show fee").unwrap());
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn repeated_plans_keep_positions_and_never_reuse_git_status() {
        let (around, mut map) = example("live-status");
        let folders = ["lower", "upper"].map(|name| around.join(name));
        for folder in &folders {
            git(folder, &["init", "-q"]).unwrap();
            git(folder, &["add", "."]).unwrap();
            git(folder, &["-c", "user.name=test", "-c", "user.email=test@localhost", "commit", "-qm", "base"]).unwrap();
        }
        let mut input = String::from("checks\nchecks fee\nchecks-each fee fee\nchecks fee\nchecks absent\n");
        for i in 1..=34 {
            input.push_str(&format!("checks{}fee\n", " ".repeat(i)));
        }
        input.push_str("checks-each fee fee\nchecks fee\nchecks\n");
        struct Sink {
            bytes: Vec<u8>,
            marker: PathBuf,
            rows: usize,
        }
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let n = bytes.len().min(13);
                self.bytes.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.rows += 1;
                if self.rows == 1 {
                    fs::write(&self.marker, "changed")?;
                }
                Ok(())
            }
        }
        let mut sink = Sink { bytes: Vec::new(), marker: folders[0].join("new file"), rows: 0 };
        map.query(input.as_bytes(), &mut sink).unwrap();
        let rows: Vec<Value> =
            String::from_utf8(sink.bytes).unwrap().lines().map(|s| serde_json::from_str(s).unwrap()).collect();
        assert_eq!(sink.rows, input.lines().count());
        assert_eq!(rows.len(), sink.rows);
        assert_eq!(rows[0]["answer"]["files"], json!([]));
        assert_eq!(rows.last().unwrap()["answer"]["unindexed"], json!(["lower/new file"]));
        assert_eq!(rows[1], rows[3]);
        assert!(rows[4]["error"].is_string());
        assert!(rows[5..39].iter().all(|row| row == &rows[1]));
        assert_eq!(rows[39], rows[2]);
        assert_eq!(rows[40], rows[1]);
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn batch_tests_keep_the_shortest_path_and_reject_partial_results() {
        let (around, mut map) = example("batch");
        let plan = map.answer("tests Money.rate page page rate").unwrap();
        assert_eq!(plan, map.answer("tests page Money.rate").unwrap());
        assert_eq!(plan["linked"].as_array().unwrap().len(), 1);
        assert_eq!(plan["linked"], map.answer("tests page").unwrap()["linked"]);
        assert_eq!(plan["checks"].as_array().unwrap().len(), 2);
        assert_eq!(plan["checks"][1]["repo"], "upper");
        assert_eq!(plan["checks"][1]["argv"], json!(["cargo", "test", "--locked", "--workspace", "--all-targets"]));
        assert_eq!(map.answer("tests page zzz aaa zzz").unwrap_err().said["names"], json!(["aaa", "zzz"]));
        assert!(map.answer("tests").is_err());
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn checks_include_only_linked_measurements_and_keep_the_full_fallback() {
        let mut map = small();
        map.nodes[3].text = format!("#[test]\n{}\nfn selling() {{}}", measure::MARK);
        map.nodes[3].file = "tests/market.rs".into();
        let mut other = node("unrelated", &map.nodes[3].text, Kind::Test);
        other.repo = "other".into();
        map.add(other);
        map.users.push(BTreeSet::new());
        let full = map.answer("tests fee pay").unwrap();
        let plan = map.answer("checks pay fee selling fee").unwrap();
        assert_eq!(full["checks"], plan["checks"]);
        assert_eq!(full["integration_files"], plan["integration_files"]);
        assert_eq!(plan["linked_count"], 1);
        assert!(plan.get("linked").is_none());
        assert_eq!(
            plan["measurements"],
            json!([{"repo":"here","argv":["cargo","test","--locked","--workspace","--all-targets","--","--ignored","--exact","--nocapture","--test-threads=1","tests::selling"]}])
        );
        assert_eq!(map.answer("checks fee").unwrap(), plan);
        assert_eq!(map.answer("checks alone").unwrap()["measurements"], json!([]));
        assert_eq!(map.answer("checks").unwrap()["files"], json!([]));
        assert!(map.answer("checks fee missing").is_err());
        map.nodes[3].text = format!("#[test]\nfn selling() {{\n{}\n}}", measure::MARK);
        assert_eq!(map.answer("checks fee").unwrap()["measurements"], json!([]));
    }

    #[test]
    fn independent_plans_share_commands_but_keep_counts_and_input_order() {
        let mut map = small();
        map.nodes[3].text = "#[test]\nfn selling() {}".into();
        map.users[2].insert(0);
        assert!(map.answer("checks-each").is_err());
        assert!(map.answer("checks-each fee missing").is_err());
        let batch = map.answer("checks-each fee pay alone fee selling").unwrap();
        assert_eq!(batch["plan_ids"], json!([0, 0, 0, 0, 0]));
        assert_eq!(batch["linked_counts"], json!([1, 1, 0, 1, 1]));
        assert_eq!(batch["plans"].as_array().unwrap().len(), 1);
        let mut extra = node("speed", &format!("#[test]\n{}\nfn speed() {{}}", measure::MARK), Kind::Test);
        extra.file = "tests/extra.rs".into();
        map.add(extra);
        map.users.push(BTreeSet::new());
        let batch = map.answer("checks-each speed fee alone").unwrap();
        assert_eq!(batch["plan_ids"], json!([0, 1, 1]));
        assert_eq!(batch["plans"][1]["integration_files"], json!(["here/tests/extra.rs"]));
        assert_eq!(batch["plans"][1]["measurements"], json!([]));
    }

    #[test]
    fn separate_checks_reconstruct_each_cross_repository_plan() {
        let (around, mut map) = example("separate");
        let batch = map.answer("checks-each page Money.rate rate page").unwrap();
        for (i, name) in ["page", "Money.rate", "rate", "page"].iter().enumerate() {
            let mut plan = batch["plans"][batch["plan_ids"][i].as_u64().unwrap() as usize].clone();
            plan["linked_count"] = batch["linked_counts"][i].clone();
            assert_eq!(plan, map.answer(&format!("checks {name}")).unwrap());
        }
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn parallel_scopes_match_individual_walks_through_cycles_across_word_boundaries() {
        let mut map = small();
        let mut names = Vec::new();
        for i in 0..137 {
            let name = format!("item{i}");
            let text = match i % 9 {
                0 => format!("#[test]\n{}\nfn {name}() {{}}", measure::MARK),
                1 => format!("#[test]\nfn {name}() {{}}"),
                _ => String::new(),
            };
            let mut item = node(&name, &text, if text.is_empty() { Kind::Code } else { Kind::Test });
            item.repo = format!("r{}", i % 5);
            let at = map.add(item);
            map.users.push(BTreeSet::from([at, at - 1, at / 2]));
            if i % 3 == 0 {
                map.users[at - 1].insert(at);
            }
            names.push(name);
        }
        names.insert(65, "item0".into());
        names.push("item64".into());
        for n in [7, 8, 63, 64, 65, 128, names.len()] {
            let batch = map.answer(&format!("checks-each {}", names[..n].join(" "))).unwrap();
            for (i, name) in names[..n].iter().enumerate() {
                let id = batch["plan_ids"][i].as_u64().unwrap() as usize;
                let mut plan = batch["plans"][id].clone();
                plan["linked_count"] = batch["linked_counts"][i].clone();
                assert_eq!(plan, map.answer(&format!("checks {name}")).unwrap());
            }
        }
        let error = map.answer(&format!("checks-each {} missing another", names.join(" "))).unwrap_err();
        assert_eq!((&error.said["error"], &error.said["names"][0]), (&json!("no_name"), &json!("missing")));
    }

    #[test]
    fn checks_map_keeps_test_membership_across_chunks_and_duplicate_inputs() {
        let mut map = small();
        map.nodes[3].text = "#[test]\nfn selling() {}".into();
        let empty = map.answer("checks-map sell").unwrap();
        assert_eq!(empty["groups"], json!([]));
        assert_eq!(empty["tests"], json!([]));
        let mut names = Vec::new();
        for i in 0..132 {
            let name = format!("job{i}");
            let at = map.add(node(&name, "", Kind::Code));
            map.users.push(BTreeSet::new());
            if i % 3 != 0 {
                map.users[at].insert(0);
            }
            if i % 7 == 0 {
                map.users[at].insert(at - 1);
                map.users[at - 1].insert(at);
            }
            let t = map.add(node(&format!("check{i}"), "#[test]\nfn check() {}", Kind::Test));
            map.users.push(BTreeSet::new());
            map.users[at].insert(t);
            names.push(name);
        }
        names.insert(64, "job1".into());
        names.extend(["job1".into(), "job65".into(), "check3".into()]);
        for n in [1, 7, 8, 63, 64, 65, 66, 128, names.len()] {
            let line = names[..n].join(" ");
            let mut batch = map.answer(&format!("checks-map {line}")).unwrap();
            let tests = batch.as_object_mut().unwrap().remove("tests").unwrap();
            let groups = batch.as_object_mut().unwrap().remove("groups").unwrap();
            assert_eq!(batch, map.answer(&format!("checks-each {line}")).unwrap());
            let mut actual = vec![Vec::new(); n];
            for mut test in tests.as_array().unwrap().clone() {
                let group = test.as_object_mut().unwrap().remove("group").unwrap().as_u64().unwrap() as usize;
                for i in groups[group].as_array().unwrap() {
                    actual[i.as_u64().unwrap() as usize].push(test.clone());
                }
            }
            for (name, mut got) in names.iter().zip(actual) {
                let mut expected = map.answer(&format!("tests {name}")).unwrap()["linked"].take();
                let expected = expected.as_array_mut().unwrap();
                for test in expected.iter_mut() {
                    test.as_object_mut().unwrap().remove("distance");
                }
                got.sort_by_key(Value::to_string);
                expected.sort_by_key(Value::to_string);
                assert_eq!(&got, expected);
            }
        }
        assert!(map.answer("checks-map").is_err());
        assert!(map.answer("checks-map job1 missing job2").is_err());
        assert!(map.answer("checks-map job1").is_ok());
    }

    #[test]
    fn sparse_ranking_matches_all_edges_and_breaks_ties_by_definition() {
        let mut map = Map::default();
        for i in 0..48 {
            map.add(node(&format!("term{}", i % 8), "", Kind::Code));
            map.users.push((0..48).filter(|j| (i * 17 + j * 5) % 11 == 0).collect());
        }
        for mask in 0..256 {
            let matches = |i: usize| mask & (1 << (i % 8)) != 0;
            let query = (0..8).filter(|&i| matches(i)).map(|i| format!("term{i}")).collect::<Vec<_>>().join(" ");
            let mut expected = (0..48).filter(|&i| matches(i)).collect::<Vec<_>>();
            let mut linked = [false; 48];
            for (i, users) in map.users.iter().enumerate() {
                for &j in users {
                    linked[i] |= matches(j);
                    linked[j] |= matches(i);
                }
            }
            expected.sort_by_key(|&i| !linked[i]);
            assert_eq!(map.search(&query), expected, "{mask}");
        }
    }

    #[test]
    fn repeated_terms_keep_weights_and_node_lengths() {
        let mut map = Map::default();
        for (name, about, text) in [("pay", "pay pay", "pay pay fee"), ("fee", "pay", "fee fee"), ("pay", "", "")] {
            let mut n = node(name, about, Kind::Code);
            n.text = text.into();
            map.add(n);
            map.users.push(BTreeSet::new());
        }
        map.search("pay");
        let index = map.terms.get().unwrap();
        assert_eq!(index["pay"], [(0, 14.0 / (15.0 + 3.0 / 60.0)), (1, 3.0 / (4.0 + 2.0 / 60.0)), (2, 6.0 / 7.0)]);
        assert_eq!(index["fee"], [(0, 1.0 / (2.0 + 3.0 / 60.0)), (1, 8.0 / (9.0 + 2.0 / 60.0))]);
        assert!(matches!(split("payments").next(), Some(Cow::Borrowed("payment"))));
    }

    #[test]
    fn terms_keep_unicode_boundaries_and_order() {
        assert_eq!(
            split("payJudge_fooBar 한글 lowerÜpper").collect::<Vec<_>>(),
            ["pay", "judg", "foo", "bar", "한글", "lower", "üpper"]
        );
        let map = small();
        assert_eq!(map.search("pay payments pay"), map.search("payments pay"));
        assert!(map.search("the of").is_empty());
    }

    #[test]
    fn name_lookup_preserves_overloads_and_exact_generic_qualifiers() {
        let mut map = small();
        assert!(map.called("Log::entry").is_err());
        for name in [
            "one::Log<T>::entry",
            "two::Log<Vec<a::B>>::entry",
            "Log::entry",
            "NotLog<T>::entry",
            "Log<T>::reentry",
            "Log<T::entry",
            "로그<T>::entry",
        ] {
            map.add(node(name, name, Kind::Code));
            map.users.push(BTreeSet::new());
        }
        for (at, name) in [(5, "first"), (6, "second"), (7, "third"), (8, "unrelated")] {
            let test = map.add(node(name, "#[test]\nfn checks() {}", Kind::Test));
            map.users.push(BTreeSet::new());
            map.users[at].insert(test);
        }
        let plan = map.answer("tests Log::entry").unwrap();
        assert_eq!(plan["linked"].as_array().unwrap().len(), 3);
        assert_eq!(plan["linked"][2]["name"], "third");
        assert_eq!(map.answer("tests Log<T>::entry").unwrap()["linked"].as_array().unwrap().len(), 1);
        assert_eq!(map.called("Log::entry").unwrap(), [5, 6, 7]);
        assert_eq!(map.called("Log<T>::entry").unwrap(), [5]);
        assert_eq!(map.called("two::Log::entry").unwrap(), [6]);
        assert_eq!(map.called("로그::entry").unwrap(), [11]);
        assert!(map.called("Log<U>::entry").is_err());
        assert_eq!(map.show(&["one::Log::entry"]).unwrap(), map.show(&["Log<T>::entry"]).unwrap());
        assert_eq!(map.impact(Some("Log::entry")).unwrap()["of"].as_array().unwrap().len(), 3, "all that were meant");
        assert_eq!(
            map.impact(Some("two::Log::entry")).unwrap(),
            map.impact(Some("two::Log<Vec<a::B>>::entry")).unwrap()
        );
        assert_eq!(map.answer("tests Log::entry Log<T>::entry").unwrap(), map.answer("tests Log::entry").unwrap());
        assert!(map.answer("tests Log::entry Unknown::entry").is_err());
    }

    #[test]
    fn a_name_is_found_by_its_end() {
        let (around, map) = example("called");
        let names = |name: &str| -> Vec<&str> {
            map.called(name).map_or(Vec::new(), |all| all.into_iter().map(|at| &*map.nodes[at].name).collect())
        };
        assert_eq!((names("show").len(), names("page"), names("ow").len()), (2, vec!["page"], 0));
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn a_number_reaches_a_test_of_another_repository() {
        let (around, mut map) = example("reach");
        let names = |from: &str| -> Vec<(&str, usize)> {
            let from = map.nodes.iter().position(|node| node.name == from).unwrap();
            map.all_users(&[from]).into_iter().map(|(at, far)| (&*map.nodes[at].name, far)).collect()
        };
        let all = [
            ("rules::RATE", 1),
            ("Money.it_is_small", 1),
            ("README.md", 1),
            ("problem high", 1),
            ("fee", 2),
            ("Shop::Shown::show", 3),
            ("Shown::show", 4),
            ("page", 5),
            ("a_page_shows_the_fee", 6),
        ];
        assert_eq!(names("Money.rate"), all);
        assert!(names("old").is_empty() && names("Shop").is_empty());
        let fee = map.nodes.iter().position(|node| node.name == "fee").unwrap();
        assert_eq!(map.row(fee), json!(["lower/src/lib.rs:1", "fee", "What is kept."]));
        let reached = map.reach(&[fee]);
        assert_eq!(reached["code"], json!({"repos":{"lower":1,"upper":2},"near":["Shop::Shown::show"]}));
        assert!(reached.get("measured").is_none());
        let page = map.nodes.iter().position(|node| node.name == "a_page_shows_the_fee").unwrap();
        map.nodes[page].text.insert_str(0, measure::MARK);
        assert_eq!(map.reach(&[fee])["measured"], json!([["upper", "a_page_shows_the_fee"]]));
        let rate = map.nodes.iter().position(|node| node.name == "Money.rate").unwrap();
        assert_eq!(map.row(rate), json!(["lower/spec/antt/src/Money.antt:4", "Money.rate", "Of every token."]));
        assert_eq!(map.around("src/lib.rs", 5), Some(4..=6));
        assert_eq!(map.around("src/lib.rs", 2), None);
        assert_eq!(
            map.without_users(),
            json!({
                "unused": [
                    ["lower/src/lib.rs:10", "old", "pub fn old() {"],
                    ["upper/src/lib.rs:1", "Shop", "pub struct Shop;"],
                ],
                "only_tested": [["upper/src/lib.rs:9", "page", "pub fn page(what: &dyn Shown) -> String {"]],
            })
        );
        assert_eq!(few(&(0..SHOWN + 2).collect::<Vec<_>>())[SHOWN], json!({"cut":2}));
        fs::remove_dir_all(around).unwrap();
    }

    #[test]
    fn what_changed_is_told_with_what_it_reaches() {
        let (around, mut map) = example("changes");
        let folders = ["lower", "upper"].map(|name| around.join(name));
        let git = |folder: &Path, args: &[&str]| {
            git(folder, &[&["-c", "user.name=test", "-c", "user.email=test@localhost"], args].concat()).unwrap()
        };
        let older = LOWER.replace("n * RATE", "n") + "\nfn gone() {}\n";
        for (folder, text) in folders.iter().zip([&*older, UPPER]) {
            let now = fs::read(folder.join("src/lib.rs")).unwrap();
            fs::write(folder.join("src/lib.rs"), text).unwrap();
            fs::write(folder.join(".gitignore"), "target\n").unwrap();
            git(folder, &["init", "-q"]);
            git(folder, &["add", "."]);
            git(folder, &["commit", "-q", "-m", "before"]);
            fs::write(folder.join("src/lib.rs"), now).unwrap();
        }
        let wanted = json!({
            "changed": ["fee"],
            "code": {"repos":{"lower":1,"upper":2},"near":["Shop::Shown::show"]},
            "tests": {"repos":{"upper":1},"near":["a_page_shows_the_fee"]},
            "gone": ["gone"],
        });
        let pending = map.answer("checks").unwrap();
        assert_eq!(pending["files"], json!(["lower/src/lib.rs"]));
        assert_eq!(pending["unindexed"], json!([]));
        assert_eq!(pending["checks"].as_array().unwrap().len(), 2);
        assert_eq!(pending["linked_count"], 1);
        assert_eq!(map.changes("HEAD").unwrap(), wanted);
        fs::write(folders[0].join("src/lib.rs"), older.replace("fn old() {", "fn old()  {")).unwrap();
        fs::write(folders[1].join("src/lib.rs"), UPPER.replace("    page(&Shop);", "    page( &Shop);")).unwrap();
        let wanted = json!({"changed":["old"],"untested":["old"],"promises":["a_page_shows_the_fee"]});
        assert_eq!(map.changes("HEAD").unwrap(), wanted);
        folders.iter().for_each(|folder| _ = git(folder, &["checkout", "-q", "."]));
        assert_eq!(map.changes("HEAD").unwrap(), json!({}));
        assert_eq!(map.answer("checks").unwrap()["checks"], json!([]));
        let mut session = Map { folders: map.folders.clone(), deferred: true, ..Map::default() };
        assert_eq!(session.answer("checks").unwrap(), map.answer("checks").unwrap());
        assert!(session.deferred);
        assert!(session.answer("checks fee").is_err());
        assert_eq!(session.answer("checks").unwrap()["files"], json!([]));
        fs::write(folders[1].join("a b\nc"), "other").unwrap();
        assert!(session.answer("checks").is_err());
        git(&folders[0], &["rm", "-q", "src/lib.rs"]);
        let unknown = map.answer("checks").unwrap();
        assert_eq!(unknown["unindexed"], json!(["lower/src/lib.rs", "upper/a b\nc"]));
        assert_eq!(unknown["files"], json!(["lower/src/lib.rs", "upper/a b\nc"]));
        assert_eq!(unknown["checks"].as_array().unwrap().len(), 2);
        fs::rename(&folders[1], around.join("moved")).unwrap();
        assert!(map.answer("checks").is_err());
        fs::remove_dir_all(around).unwrap();
    }
}
