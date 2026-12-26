use crate::Result;
use crate::fault::{At, fault, text_of};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

mod boot;
const FILE: &str = "spec/graph.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Graph {
    repo: String,
    roots: Vec<String>,
    nodes: Vec<Node>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Node {
    id: String,
    #[serde(default, rename = "in", skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<String>,
    out: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uses: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    op: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    guard: Vec<String>,
    src: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    test: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    example: Option<serde_json::Value>,
}

fn unique(items: &[String]) -> bool {
    items.iter().all(|s| !s.trim().is_empty()) && items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

impl Graph {
    fn read(text: &str) -> Result<Self> {
        let graph: Self = serde_json::from_str(text)?;
        let valid = |id: &str| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        };
        let mut ids = BTreeSet::new();
        for n in &graph.nodes {
            if !valid(&n.id)
                || n.out.is_empty()
                || n.src.is_empty()
                || n.uses.iter().any(|edge| {
                    !edge
                        .split_once('/')
                        .is_some_and(|(repo, id)| valid(repo) && repo != "." && repo != ".." && valid(id))
                })
                || [&n.uses, &n.inputs, &n.out, &n.guard, &n.src, &n.test].iter().any(|xs| !unique(xs))
            {
                return Err(fault!("invalid_node", "file": FILE, "node": n.id));
            }
            for i in &n.inputs {
                if !ids.contains(i) {
                    return Err(fault!("no_earlier_node", "file": FILE, "node": n.id, "in": i));
                }
            }
            if !ids.insert(&n.id) {
                return Err(fault!("duplicate_node", "file": FILE, "node": n.id));
            }
        }
        if !valid(&graph.repo)
            || graph.roots.is_empty()
            || !unique(&graph.roots)
            || graph.roots.iter().any(|id| !ids.contains(id))
        {
            return Err(fault!("invalid_graph", "file": FILE, "fields": ["repo", "roots"]));
        }
        Ok(graph)
    }

    fn select(&self, ids: &[&str]) -> Result<Vec<&Node>> {
        let mut need: BTreeSet<_> = ids.iter().copied().collect();
        let mut selected = Vec::new();
        for n in self.nodes.iter().rev() {
            if need.remove(n.id.as_str()) {
                need.extend(n.inputs.iter().map(String::as_str));
                selected.push(n);
            }
        }
        if let Some(missing) = need.first() {
            return Err(unknown(missing));
        }
        selected.reverse();
        Ok(selected)
    }

    fn evidence(&self, root: &Path) -> Result<Value> {
        let mut files = BTreeMap::new();
        for n in &self.nodes {
            for reference in n.src.iter().chain(&n.test) {
                let (file, anchor) = reference.split_once('#').unwrap_or((reference, ""));
                let path = Path::new(file);
                if !path.components().all(|c| matches!(c, Component::Normal(_)))
                    || !matches!(path.extension().and_then(|x| x.to_str()), Some("rs" | "antt" | "smt2" | "rt" | "txt"))
                    || reference.ends_with('#')
                {
                    return Err(fault!("invalid_reference", "file": FILE, "node": n.id, "reference": reference));
                }
                let text = match files.entry(file) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(fs::read_to_string(root.join(path)).at("node", &n.id).at("reference", reference)?)
                    }
                };
                if !text.contains(anchor) {
                    return Err(fault!("missing_reference", "file": FILE, "node": n.id, "reference": reference));
                }
            }
        }
        boot::entry(self, root)
    }
}

fn unknown(node: &str) -> crate::Fault {
    fault!("unknown_node", "node": node).next(&["graph", "--list"])
}

struct Session {
    home: String,
    graphs: BTreeMap<String, Graph>,
    siblings: BTreeMap<String, std::path::PathBuf>,
}

impl Session {
    fn new(local: Graph, folders: Vec<std::path::PathBuf>) -> Self {
        let siblings =
            folders.into_iter().filter_map(|path| Some((path.file_name()?.to_str()?.to_owned(), path))).collect();
        let home = local.repo.clone();
        Self { graphs: BTreeMap::from([(home.clone(), local)]), home, siblings }
    }

    fn load(&mut self, repo: &str) -> Result<&Graph> {
        if !self.graphs.contains_key(repo) {
            let folder = self.siblings.get(repo).ok_or_else(|| fault!("unknown_repository", "repo": repo))?;
            let text = text_of(folder.join(FILE)).at("repo", repo)?;
            let graph = Graph::read(&text).at("repo", repo)?;
            if graph.repo != repo {
                return Err(fault!("other_repository", "repo": repo, "found": graph.repo));
            }
            self.graphs.insert(repo.to_owned(), graph);
        }
        Ok(&self.graphs[repo])
    }

    fn answer(&mut self, line: &str) -> Result<String> {
        let mut words = line.split_whitespace().peekable();
        let linked = words.next_if_eq(&"--linked").is_some();
        let mut work = BTreeMap::<String, BTreeSet<String>>::new();
        for word in words {
            let (repo, id) = word.split_once('/').unwrap_or((&self.home, word));
            work.entry(repo.to_owned()).or_default().insert(id.to_owned());
        }
        if work.is_empty() {
            return Err(fault!("no_ids", "form": "[--linked] [REPO/]ID..."));
        }
        let mut chosen = BTreeMap::<String, BTreeSet<String>>::new();
        while let Some((repo, ids)) = work.pop_first() {
            let names = chosen.entry(repo.clone()).or_default();
            let pending = ids.difference(names).map(String::as_str).collect::<Vec<_>>();
            if pending.is_empty() {
                continue;
            }
            let g = self.load(&repo)?;
            let nodes = g.select(&pending).at("repo", &repo)?;
            for node in nodes {
                if names.insert(node.id.clone()) && linked {
                    for use_id in &node.uses {
                        let (target, key) = use_id.split_once('/').unwrap();
                        work.entry(target.to_owned()).or_default().insert(key.to_owned());
                    }
                }
            }
        }
        let mut result = BTreeMap::new();
        for (repo, names) in chosen {
            let nodes = self.graphs[&repo].nodes.iter().filter(|n| names.contains(&n.id)).collect::<Vec<_>>();
            result.insert(repo, nodes);
        }
        Ok(serde_json::to_string(&result)?)
    }

    fn stream(&mut self, input: impl std::io::BufRead, mut output: impl std::io::Write) -> Result<Value> {
        for line in input.lines() {
            match self.answer(&line?) {
                Ok(data) => writeln!(output, "{{\"answer\":{data}}}")?,
                Err(fault) => writeln!(output, "{fault}")?,
            }
            output.flush()?;
        }
        Ok(Value::Null)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    base: String,
    #[serde(default)]
    put: Vec<Node>,
    #[serde(default)]
    remove: Vec<String>,
    roots: Option<Vec<String>>,
}

fn edit(root: &Path, change: Edit) -> Result<Value> {
    use std::io::Write;
    let file = root.join(FILE);
    let lock = fs::OpenOptions::new().create(true).append(true).open(root.join("target/graph.lock"))?;
    lock.lock()?;
    let old = text_of(&file)?;
    if change.base != crate::digest(&old) {
        return Err(fault!("stale_base", "base": change.base).next(&["graph", "--state"]));
    }
    let mut graph = Graph::read(&old)?;
    let mut touched = BTreeSet::new();
    for id in change.remove {
        let at = graph.nodes.iter().position(|n| n.id == id).ok_or_else(|| unknown(&id))?;
        graph.nodes.remove(at);
        touched.insert(id);
    }
    for node in change.put {
        if !touched.insert(node.id.clone()) {
            return Err(fault!("edited_twice", "node": node.id));
        }
        match graph.nodes.iter_mut().find(|n| n.id == node.id) {
            Some(place) => *place = node,
            None => graph.nodes.push(node),
        }
    }
    if let Some(roots) = change.roots {
        graph.roots = roots;
    }
    let nodes = graph.nodes.iter().map(serde_json::to_string).collect::<std::result::Result<Vec<_>, _>>()?;
    let next = format!(
        "{{\"repo\":\"{}\",\"roots\":{},\"nodes\":[\n{}\n]}}\n",
        graph.repo,
        serde_json::to_string(&graph.roots)?,
        nodes.join(",\n")
    );
    Graph::read(&next)?.evidence(root)?;
    if old != next {
        let temp = file.with_extension(format!("{}.tmp", std::process::id()));
        let mut handle = fs::File::create_new(&temp)?;
        let result =
            handle.write_all(next.as_bytes()).and_then(|_| handle.sync_all()).and_then(|_| fs::rename(&temp, &file));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result?;
    }
    Ok(
        json!({"base":crate::digest(&next),"changed":old!=next,"_links":{"next":{"href":"formal:gen","argv":["cargo","formal","gen"]}}}),
    )
}

fn link(id: &str) -> serde_json::Value {
    json!({"href":format!("formal:graph/{id}"),"argv":["cargo","formal","graph","--nav",id]})
}

fn navigate(g: &Graph, id: Option<&str>) -> Result<Value> {
    let mut links = json!({"home":{"href":"formal:graph","argv":["cargo","formal","graph","--nav"]},"tools":link("@tools"),"tasks":link("@tasks")});
    let mut data = json!({"repo":g.repo});
    match id {
        None => {
            links["roots"] = g.roots.iter().map(|s| link(s)).collect();
            links["edit-state"] = json!({"href":"formal:graph/state","argv":["cargo","formal","graph","--state"]});
            links["stream"] = json!({"href":"formal:graph/stream","argv":["cargo","formal","graph","-"],"stdin":"[--linked] [REPO/]ID..."});
        }
        Some("@tools") => {
            for (group, name) in crate::names() {
                if links[group].is_null() {
                    links[group] = json!([]);
                }
                links[group].as_array_mut().unwrap().push(link(&format!("@:{name}")));
            }
        }
        Some("@tasks") => links["item"] = g.nodes.iter().map(|n| link(&n.id)).collect(),
        Some(key) if key.starts_with("@:") => {
            let name = &key[2..];
            data["calls"] = crate::help(name)?;
        }
        Some(key) => {
            let n = g.nodes.iter().find(|n| n.id == key).ok_or_else(|| unknown(key))?;
            data["task"] = serde_json::to_value(n)?;
            links["edit-state"] =
                json!({"href":format!("formal:graph/state/{key}"),"argv":["cargo","formal","graph","--state",key]});
            links["requires"] = n.inputs.iter().map(|s| link(s)).collect();
            links["enables"] =
                g.nodes.iter().filter(|dep| dep.inputs.contains(&n.id)).map(|dep| link(&dep.id)).collect();
            links["closure"] =
                json!({"href":format!("formal:graph/slice/{key}"),"argv":["cargo","formal","graph",key]});
            if !n.uses.is_empty() {
                links["linked"] = json!({"href":format!("formal:graph/linked/{key}"),"argv":["cargo","formal","graph","-"],"stdin":format!("--linked {key}")});
            }
        }
    }
    links["self"] = id.map(link).unwrap_or_else(|| links["home"].clone());
    data["_links"] = links;
    Ok(data)
}

pub fn affected(folders: &BTreeMap<String, std::path::PathBuf>, files: &BTreeSet<String>) -> Vec<String> {
    let mut ids = Vec::new();
    for (name, folder) in folders {
        let prefix = format!("{name}/");
        let paths: BTreeSet<_> = files.iter().filter_map(|file| file.strip_prefix(&prefix)).collect();
        if paths.is_empty() {
            continue;
        }
        let Some(g) = fs::read_to_string(folder.join(FILE)).ok().and_then(|s| Graph::read(&s).ok()) else { continue };
        for node in g.nodes {
            if node.src.iter().chain(&node.test).any(|r| paths.contains(r.split('#').next().unwrap())) {
                ids.push(format!("{}/{id}", g.repo, id = node.id));
            }
        }
    }
    ids
}

pub fn query(ids: &[&str]) -> Result<Value> {
    if ids == ["--edit"] {
        fs::create_dir_all("target")?;
        return edit(Path::new("."), serde_json::from_reader(std::io::stdin().lock())?);
    }
    let text = text_of(FILE)?;
    let graph = Graph::read(&text)?;
    match ids {
        ["--nav"] => navigate(&graph, None),
        ["--nav", id] => navigate(&graph, Some(id)),
        ["--state", names @ ..] => Ok(
            json!({"repo":graph.repo,"base":crate::digest(&text),"roots":graph.roots,"nodes":graph.select(names)?,"_links":{"edit":{"href":"formal:graph/edit","argv":["cargo","formal","graph","--edit"],"stdin":{"base":crate::digest(&text),"put":[],"remove":[]},"node":{"required":["id","out","src"],"optional":["in","uses","guard","op","test","example"]},"semantics":"replace entire nodes or append new ones in prerequisite order, optional roots replacement"}}}),
        ),
        ["-"] => Session::new(graph, crate::ship::around()?).stream(std::io::stdin().lock(), std::io::stdout().lock()),
        [] => Ok(json!(graph.roots)),
        ["--list"] => Ok(graph.nodes.iter().map(|n| n.id.as_str()).collect()),
        _ => Ok(json!(graph.select(ids)?)),
    }
}

pub fn generate(outputs: &mut BTreeMap<String, String>) -> Result<()> {
    if !Path::new(FILE).try_exists()? {
        return Ok(());
    }
    let g = Graph::read(&text_of(FILE)?)?;
    let boot = g.evidence(Path::new("."))?;
    let readme =
        format!("<!-- Generated by `cargo formal gen` from {FILE}. -->\n\n# {}\n\n```json\n{boot}\n```", g.repo);
    let agents = "Start with `cargo formal`. Follow _links, inspect guards. Use graph --state and --edit through cargo formal. Write tools in Rust. After edits run `cargo formal gen`, pipe `checks` to a fresh `cargo formal query -`, run checks and measurements argv in their repos, then `cargo formal ship MESSAGE`.";
    for (file, body) in [("README.md", readme.as_str()), ("AGENTS.md", agents), ("CLAUDE.md", "@AGENTS.md")] {
        let text = format!("{body}\n");
        if outputs.insert(file.into(), text).is_some() {
            return Err(fault!("generated_twice", "file": file, "by": [FILE, "@doc"]));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
