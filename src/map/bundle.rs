use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{Answer, CommandLine, Map, Plan, SHOWN};
use crate::{Result, digest, rules};

const NAME: usize = 4;
const TEXT: usize = 8;
const NEAR: usize = 3;

pub(super) type Marks = Vec<String>;

#[derive(Default)]
pub(super) struct Files(BTreeMap<PathBuf, Option<(SystemTime, u64)>>);

impl Files {
    pub(super) fn note(&mut self, path: &Path) {
        self.note_file(path);
        path.parent().into_iter().for_each(|folder| self.note_file(folder));
    }

    pub(super) fn note_file(&mut self, path: &Path) {
        self.0.entry(path.into()).or_insert_with(|| stamp(path));
    }

    pub(super) fn are_fresh(&self) -> bool {
        self.0.iter().all(|(path, seen)| stamp(path) == *seen)
    }

    pub(super) fn are_before(&self, time: SystemTime) -> bool {
        self.0.values().flatten().all(|(changed, _)| *changed < time)
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let data = fs::metadata(path).ok()?;
    Some((data.modified().ok()?, if data.is_dir() { 0 } else { data.len() }))
}

#[derive(Serialize)]
struct Definition<'a> {
    id: String,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
}

// refs[i] are the positions in definitions of what input i names.
#[derive(Serialize)]
pub(super) struct Definitions<'a> {
    definitions: Vec<Definition<'a>>,
    refs: Vec<Vec<usize>>,
}

type Rows<'a> = BTreeMap<String, Vec<(&'a str, usize, usize)>>;

#[derive(Serialize)]
pub(super) struct Bundle<'a> {
    #[serde(flatten)]
    named: Definitions<'a>,
    users: Rows<'a>,
    tests: Rows<'a>,
    checks: Vec<CommandLine<'a>>,
    integration_files: BTreeSet<&'a String>,
    measurements: Option<Vec<CommandLine<'a>>>,
}

pub(super) fn is_id(name: &str) -> bool {
    name.contains('~')
}

impl Map {
    fn mark(&self, at: usize) -> &str {
        let mark =
            |node: &super::Node| format!("{}{}", &digest(&node.name)[..NAME], &digest(node.text.trim_end())[..TEXT]);
        &self.marks.get_or_init(|| self.nodes.iter().map(mark).collect())[at]
    }

    fn id(&self, at: usize) -> String {
        let node = &self.nodes[at];
        format!("{}/{}:{}~{}", node.repo, node.file, node.lines.start(), self.mark(at))
    }

    pub(super) fn identified_line(&self, at: usize) -> String {
        self.line_as(at, self.id(at))
    }

    fn ids(&self, all: &[usize]) -> String {
        let shown = all.iter().take(SHOWN).map(|at| self.id(*at)).collect::<Vec<_>>().join(" ");
        if all.len() > SHOWN { format!("{shown} and {} more", all.len() - SHOWN) } else { shown }
    }

    // Lines above may shift; the file, the name and the text may not.
    pub(super) fn identified(&self, id: &str) -> Result<usize> {
        let parts = id.rsplit_once('~').and_then(|(place, mark)| Some((place.rsplit_once(':')?, mark)));
        let Some(((file, line), mark)) = parts.filter(|(_, mark)| mark.len() == NAME + TEXT && mark.is_ascii()) else {
            return Err(format!("no ID {id}\nnext: find-ids WORDS").into());
        };
        let all = |fits: &dyn Fn(usize) -> bool| (0..self.nodes.len()).filter(|at| fits(*at)).collect::<Vec<_>>();
        let is_here = |at: usize| {
            let node = &self.nodes[at];
            file.strip_prefix(&*node.repo).and_then(|file| file.strip_prefix('/')) == Some(&*node.file)
        };
        let same = all(&|at| self.mark(at) == mark && is_here(at));
        let on_line = |at: &&usize| self.nodes[**at].lines.start().to_string() == line;
        match same.as_slice() {
            [at] => return Ok(*at),
            [] => {}
            _ => {
                let exact: Vec<_> = same.iter().filter(on_line).collect();
                return match exact.as_slice() {
                    [at] => Ok(**at),
                    _ => Err(format!("ambiguous {id}: {}", self.ids(&same)).into()),
                };
            }
        }
        let (name, text) = mark.split_at(NAME);
        let changed = all(&|at| self.mark(at).starts_with(name) && is_here(at));
        let moved = all(&|at| self.mark(at).ends_with(text));
        Err(match (changed.as_slice(), moved.as_slice()) {
            ([], []) => format!("deleted {id}\nnext: find-ids WORDS"),
            ([], moved) => format!("moved {id}: {}", self.ids(moved)),
            (changed, _) => format!("changed {id}: {}", self.ids(changed)),
        }
        .into())
    }

    fn definitions(&self, found: Vec<Vec<usize>>, have: &BTreeSet<usize>) -> Definitions<'_> {
        let mut places = HashMap::new();
        let mut definitions = Vec::new();
        let refs = found.into_iter().map(|hits| {
            let place = |at| {
                *places.entry(at).or_insert_with(|| {
                    let node = &self.nodes[at];
                    let text = (!have.contains(&at)).then_some(&*node.text);
                    definitions.push(Definition { id: self.id(at), name: &node.name, text });
                    definitions.len() - 1
                })
            };
            hits.into_iter().map(place).collect()
        });
        Definitions { refs: refs.collect(), definitions }
    }

    // As `show` where that takes no more bytes: always when nothing repeats.
    pub(super) fn show_each(&self, names: &[&str]) -> Result<Answer<'_>> {
        let found = names.iter().map(|name| self.called(name)).collect::<Result<Vec<_>>>()?;
        let plain = Answer::Text(self.shown(found.iter().flatten()));
        let count = found.iter().flatten().count();
        if found.iter().flatten().collect::<BTreeSet<_>>().len() == count {
            return Ok(plain);
        }
        let each = Answer::Definitions(self.definitions(found, &BTreeSet::new()));
        Ok(if serde_json::to_vec(&each)?.len() < serde_json::to_vec(&plain)?.len() { each } else { plain })
    }

    pub(super) fn ids_of(&self, names: &[&str]) -> Result<String> {
        let found = names.iter().map(|name| self.called(name)).collect::<Result<Vec<_>>>()?;
        Ok(found.into_iter().flatten().map(|at| self.id(at)).collect::<Vec<_>>().join("\n"))
    }

    fn one(&self, name: &str) -> Result<usize> {
        if is_id(name) {
            return self.identified(name);
        }
        match self.matches(name).as_slice() {
            [at] => Ok(*at),
            [] => {
                let near = self.search(name);
                let near = self.ids(&near[..near.len().min(NEAR)]);
                Err(format!("no {name}{}{near}", if near.is_empty() { "" } else { "; near: " }).into())
            }
            several => Err(format!("ambiguous {name}: {}", self.ids(several)).into()),
        }
    }

    pub(super) fn bundle(&self, args: &[&str]) -> Result<Bundle<'_>> {
        let (mut rows, mut bytes) = (rules::ANSWER_ROWS as usize, rules::ANSWER_BYTES as usize);
        let (mut have, mut names) = (BTreeSet::new(), Vec::new());
        for arg in args {
            match arg.split_once('=') {
                Some(("rows", n)) => rows = n.parse().map_err(|_| format!("{arg}: expected a number"))?,
                Some(("bytes", n)) => bytes = n.parse().map_err(|_| format!("{arg}: expected a number"))?,
                Some(("have", id)) => have.extend(self.identified(id)),
                _ => names.push(*arg),
            }
        }
        let (mut from, mut wrong) = (Vec::new(), String::new());
        for name in &names {
            match self.one(name) {
                Ok(at) => from.push(at),
                Err(error) => writeln!(wrong, "{error}")?,
            }
        }
        if !wrong.is_empty() || names.is_empty() {
            return Err(if names.is_empty() { "expected bundle NAME.." } else { wrong.trim_end() }.into());
        }
        let whole = self.bundle_of(&from, &have);
        let needs = whole.size()?;
        let fits = |(r, b): (usize, usize)| r <= rows && b <= bytes;
        if fits(needs) {
            return Ok(whole);
        }
        let mut alone = (0, 0);
        for at in &from {
            let (r, b) = self.bundle_of(&[*at], &have).size()?;
            alone = (alone.0.max(r), alone.1.max(b));
        }
        let mut first = 0;
        while fits(self.bundle_of(&from[..=first], &have).size()?) {
            first += 1;
        }
        Err(format!(
            "too small: needs rows={} bytes={}, one by one rows={} bytes={}; missing: {}",
            needs.0,
            needs.1,
            alone.0,
            alone.1,
            names[first..].join(" ")
        )
        .into())
    }

    fn bundle_of(&self, from: &[usize], have: &BTreeSet<usize>) -> Bundle<'_> {
        let named = self.definitions(from.iter().map(|at| vec![*at]).collect(), have);
        let mut from = from.to_vec();
        from.sort_unstable();
        from.dedup();
        let (mut users, mut tests) = (Rows::new(), Rows::new());
        let mut add = |at: usize, far| {
            let node = &self.nodes[at];
            let to = if node.is_promise() { &mut tests } else { &mut users };
            let file = to.entry(format!("{}/{}", node.repo, node.file)).or_default();
            file.push((&*node.name, *node.lines.start(), far));
        };
        from.iter().filter(|at| self.nodes[**at].is_promise()).for_each(|at| add(*at, 0));
        self.visit_users(&from, add);
        let Plan { checks, integration_files, measurements, .. } = self.plan(Some(&from), true);
        Bundle { named, users, tests, checks, integration_files, measurements }
    }
}

impl Bundle<'_> {
    fn size(&self) -> Result<(usize, usize)> {
        let count = |rows: &Rows| rows.values().map(Vec::len).sum::<usize>();
        let rows = self.named.definitions.len() + count(&self.users) + count(&self.tests);
        Ok((rows, serde_json::to_vec(self)?.len() + "{\"answer\":}\n".len()))
    }
}
