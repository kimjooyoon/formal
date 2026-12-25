use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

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
                return Err(format!("{FILE}: invalid node {}", n.id).into());
            }
            for i in &n.inputs {
                if !ids.contains(i) {
                    return Err(format!("{FILE}: {} requires earlier {i}", n.id).into());
                }
            }
            if !ids.insert(&n.id) {
                return Err(format!("{FILE}: duplicate {}", n.id).into());
            }
        }
        if !valid(&graph.repo)
            || graph.roots.is_empty()
            || !unique(&graph.roots)
            || graph.roots.iter().any(|id| !ids.contains(id))
        {
            return Err(format!("{FILE}: invalid repo or roots").into());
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
            return Err(format!("unknown graph node {missing}").into());
        }
        selected.reverse();
        Ok(selected)
    }

    fn evidence(&self, root: &Path) -> Result<()> {
        let mut files = BTreeMap::new();
        for n in &self.nodes {
            for reference in n.src.iter().chain(&n.test) {
                let (file, anchor) = reference.split_once('#').unwrap_or((reference, ""));
                let path = Path::new(file);
                if !path.components().all(|c| matches!(c, Component::Normal(_)))
                    || !matches!(path.extension().and_then(|x| x.to_str()), Some("rs" | "antt" | "smt2" | "rt" | "txt"))
                    || reference.ends_with('#')
                {
                    return Err(format!("{FILE}: {} invalid {reference}", n.id).into());
                }
                let text = match files.entry(file) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => e.insert(
                        fs::read_to_string(root.join(path)).map_err(|err| format!("{FILE}: {} {file}: {err}", n.id))?,
                    ),
                };
                if !text.contains(anchor) {
                    return Err(format!("{FILE}: {} missing {reference}", n.id).into());
                }
            }
        }
        Ok(())
    }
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
            let folder = self.siblings.get(repo).ok_or_else(|| format!("unknown graph repository {repo}"))?;
            let graph =
                Graph::read(&fs::read_to_string(folder.join(FILE)).map_err(|e| format!("{repo}/{FILE}: {e}"))?)?;
            if graph.repo != repo {
                return Err(format!("expected {repo}, found {}", graph.repo).into());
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
            return Err("expected [--linked] [REPO/]ID...".into());
        }
        let mut chosen = BTreeMap::<String, BTreeSet<String>>::new();
        while let Some((repo, ids)) = work.pop_first() {
            let names = chosen.entry(repo.clone()).or_default();
            let pending = ids.difference(names).map(String::as_str).collect::<Vec<_>>();
            if pending.is_empty() {
                continue;
            }
            let g = self.load(&repo)?;
            let nodes = g.select(&pending).map_err(|e| format!("{repo}: {e}"))?;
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

    fn stream(&mut self, input: impl std::io::BufRead, mut output: impl std::io::Write) -> Result<String> {
        for line in input.lines() {
            match self.answer(&line?) {
                Ok(data) => writeln!(output, "{{\"answer\":{data}}}")?,
                Err(e) => writeln!(output, "{{\"error\":{}}}", serde_json::to_string(&e.to_string())?)?,
            }
            output.flush()?;
        }
        Ok(String::new())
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

fn edit(root: &Path, change: Edit) -> Result<String> {
    use std::io::Write;
    let file = root.join(FILE);
    let lock = fs::OpenOptions::new().create(true).append(true).open(root.join("target/graph.lock"))?;
    lock.lock()?;
    let old = fs::read_to_string(&file)?;
    if change.base != crate::digest(&old) {
        return Err("stale graph base: refresh --state".into());
    }
    let mut graph = Graph::read(&old)?;
    let mut touched = BTreeSet::new();
    for id in change.remove {
        let at = graph.nodes.iter().position(|n| n.id == id).ok_or_else(|| format!("unknown node {id}"))?;
        graph.nodes.remove(at);
        touched.insert(id);
    }
    for node in change.put {
        if !touched.insert(node.id.clone()) {
            return Err(format!("conflicting edit {}", node.id).into());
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
    Ok(json!({"base":crate::digest(&next),"changed":old!=next,"_links":{"next":{"href":"formal:gen","argv":["cargo","formal","gen"]}}}).to_string())
}

fn link(id: &str) -> serde_json::Value {
    json!({"href":format!("formal:graph/{id}"),"argv":["cargo","formal","graph","--nav",id]})
}

fn navigate(g: &Graph, id: Option<&str>) -> Result<String> {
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
            data["help"] = crate::help(name)?.into();
        }
        Some(key) => {
            let n = g.nodes.iter().find(|n| n.id == key).ok_or_else(|| format!("unknown graph node {key}"))?;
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
    Ok(data.to_string())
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

pub fn query(ids: &[&str]) -> Result<String> {
    if ids == ["--edit"] {
        fs::create_dir_all("target")?;
        return edit(Path::new("."), serde_json::from_reader(std::io::stdin().lock())?);
    }
    let text = fs::read_to_string(FILE)?;
    let graph = Graph::read(&text)?;
    match ids {
        ["--nav"]=>navigate(&graph,None),
        ["--nav",id]=>navigate(&graph,Some(id)),
        ["--state", names @ ..]=>Ok(json!({"repo":graph.repo,"base":crate::digest(&text),"roots":graph.roots,"nodes":graph.select(names)?,"_links":{"edit":{"href":"formal:graph/edit","argv":["cargo","formal","graph","--edit"],"stdin":{"base":crate::digest(&text),"put":[],"remove":[]},"node":{"required":["id","out","src"],"optional":["in","uses","guard","op","test","example"]},"semantics":"replace entire nodes or append new ones in prerequisite order, optional roots replacement"}}}).to_string()),
        ["-"] => Session::new(graph, crate::ship::around()?).stream(std::io::stdin().lock(), std::io::stdout().lock()),
        [] => Ok(serde_json::to_string(&graph.roots)?),
        ["--list"] => Ok(serde_json::to_string(&graph.nodes.iter().map(|n| &n.id).collect::<Vec<_>>())?),
        _ => Ok(serde_json::to_string(&graph.select(ids)?)?),
    }
}

pub fn generate(outputs: &mut BTreeMap<String, String>) -> Result<()> {
    if !Path::new(FILE).try_exists()? {
        return Ok(());
    }
    let g = Graph::read(&fs::read_to_string(FILE)?)?;
    g.evidence(Path::new("."))?;
    let boot = json!({"_links":{"entry":{"href":"formal:graph","argv":["cargo","formal"]}}});
    // Only the README says where it comes from: agents read the others whole in every session.
    let readme =
        format!("<!-- Generated by `cargo formal gen` from {FILE}. -->\n\n# {}\n\n```json\n{boot}\n```", g.repo);
    let agents = "Start with `cargo formal`. Follow _links, inspect guards. Use graph --state and --edit through cargo formal. Write tools in Rust. After edits run `cargo formal gen`, pipe `checks` to a fresh `cargo formal query -`, run checks and measurements argv in their repos, then `cargo formal ship MESSAGE`.";
    for (file, body) in [("README.md", readme.as_str()), ("AGENTS.md", agents), ("CLAUDE.md", "@AGENTS.md")] {
        let text = format!("{body}\n");
        if outputs.insert(file.into(), text).is_some() {
            return Err(format!("{file}: graph conflicts with @doc").into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"repo":"m","roots":["a"],"nodes":[{"id":"a","out":["job"],"src":["src.rs#fn open("]},{"id":"b","in":["a"],"out":["quote"],"src":["src.rs"]},{"id":"c","in":["a","b"],"out":["ticket"],"src":["src.rs"]},{"id":"d","out":["other"],"src":["src.rs"]}]}"#;

    #[test]
    fn linked_graphs_share_nodes_stop_at_cycles_and_pin_each_first_read() {
        let root = crate::tests::folder("linked-graph");
        let other = root.join("other");
        fs::create_dir_all(other.join("spec")).unwrap();
        let link = |target: &str| SAMPLE.replace("\"id\":\"a\"", &format!("\"id\":\"a\",\"uses\":[\"{target}\"]"));
        fs::write(other.join(FILE), link("m/c").replace("\"repo\":\"m\"", "\"repo\":\"other\"")).unwrap();
        let mut session = Session::new(Graph::read(&link("other/b")).unwrap(), vec![other]);
        let mut buf = Vec::new();
        session.stream(&b"c\n--linked c m/b c\nother/missing c\n\n../unknown\na\n"[..], &mut buf).unwrap();
        let rows = String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0]["answer"]["m"], rows[1]["answer"]["m"]);
        assert!(rows[0]["answer"].get("other").is_none());
        assert_eq!(rows[1]["answer"]["other"].as_array().unwrap().len(), 2);
        for row in &rows[2..5] {
            assert!(row["error"].is_string() && row.get("answer").is_none());
        }
        assert_eq!(rows[5]["answer"]["m"].as_array().unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
        assert_eq!(session.answer("--linked c").unwrap(), session.answer("m/c other/b").unwrap());
        for bad in ["a", "../x", "a/", "a/b/c", "/b"] {
            assert!(Graph::read(&link(bad)).is_err());
        }
    }

    #[test]
    fn graph_session_rejects_mislabeled_checkout_without_caching_it() {
        let root = crate::tests::folder("graph-label");
        let other = root.join("other");
        fs::create_dir_all(other.join("spec")).unwrap();
        let mut s = Session::new(Graph::read(SAMPLE).unwrap(), vec![other.clone()]);
        fs::write(other.join(FILE), SAMPLE).unwrap();
        assert!(s.answer("b other/a").is_err());
        fs::write(other.join(FILE), SAMPLE.replace("\"repo\":\"m\"", "\"repo\":\"other\"")).unwrap();
        assert!(s.answer("b other/a").is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn edit_checks_version_dependencies_anchors_and_whole_patch_before_replacing() {
        let root = crate::tests::folder("graph-edit");
        for name in ["spec", "target"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let file = root.join(FILE);
        fs::write(&file, SAMPLE).unwrap();
        fs::write(root.join("src.rs"), "fn open() {}").unwrap();
        let base = crate::digest(SAMPLE);
        let patch = |v| edit(&root, serde_json::from_value(v).unwrap());
        for bad in [
            json!({"base":base,"remove":["a"]}),
            json!({"base":base,"remove":["d","missing"]}),
            json!({"base":base,"roots":["bad"]}),
            json!({"base":base,"put":[{"id":"d","out":["x"],"src":["src.rs#absent"]}]}),
            json!({"base":base,"remove":["b"],"put":[{"id":"b","out":["x"],"src":["src.rs"]}]}),
        ] {
            assert!(patch(bad).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), SAMPLE);
        }
        let good = json!({"base":base,"remove":["d"],"put":[{"id":"e","in":["b"],"src":["src.rs"],"out":["ok"]}],"roots":["e"]});
        patch(good.clone()).unwrap();
        assert!(patch(good).is_err());
        let g = Graph::read(&fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(g.select(&["e"]).unwrap().len(), 3);
        assert_eq!(g.roots, ["e"]);
        assert!(g.select(&["d"]).is_err());
        let links = affected(&BTreeMap::from([("m".into(), root.clone())]), &BTreeSet::from(["m/src.rs".into()]));
        assert_eq!(links, ["m/a", "m/b", "m/c", "m/e"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn navigation_exposes_every_registered_tool_and_both_directions() {
        let g = Graph::read(SAMPLE).unwrap();
        let nav = |id: &str| serde_json::from_str::<serde_json::Value>(&navigate(&g, Some(id)).unwrap()).unwrap();
        let tools = nav("@tools");
        for (group, name) in crate::names() {
            let target = format!("@:{name}");
            assert!(tools["_links"][group].as_array().unwrap().contains(&link(&target)));
            let said = nav(&target)["help"].as_str().unwrap().to_string();
            assert!(said.lines().all(|line| crate::first(line).trim_end_matches(':') == name), "{said}");
        }
        assert_eq!(
            tools["_links"]["keep"].as_array().unwrap().iter().filter(|one| **one == link("@:worktree")).count(),
            1
        );
        assert!(navigate(&g, Some("@:nothing")).is_err());
        assert_eq!(nav("b")["_links"]["requires"][0], link("a"));
        assert_eq!(nav("b")["_links"]["enables"][0], link("c"));
        assert!(navigate(&g, Some("absent")).is_err());
    }

    #[test]
    fn graph_slices_share_prerequisites_and_reject_partial_requests() {
        let g = Graph::read(SAMPLE).unwrap();
        let names = g.select(&["c", "a", "c"]).unwrap().iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["a", "b", "c"]);
        assert!(g.select(&["a", "unknown"]).is_err());
        for bad in [
            SAMPLE.replace("\"id\":\"d\"", "\"id\":\"b\""),
            SAMPLE.replace("[\"a\",\"b\"]", "[\"a\",\"c\"]"),
            SAMPLE.replace("[\"a\",\"b\"]", "[\"b\",\"b\"]"),
            SAMPLE.replace("\"roots\":[\"a\"]", "\"roots\":[\"x\"]"),
        ] {
            assert!(Graph::read(&bad).is_err());
        }
    }

    #[test]
    fn graph_rejects_missing_evidence_and_outside_paths() {
        let root = crate::tests::folder("graph-evidence");
        let g = Graph::read(SAMPLE).unwrap();
        assert!(g.evidence(&root).is_err());
        fs::write(root.join("src.rs"), "fn open() {}").unwrap();
        g.evidence(&root).unwrap();
        for bad in [SAMPLE.replace("fn open", "fn closed"), SAMPLE.replace("src.rs", "../src.rs")] {
            assert!(Graph::read(&bad).unwrap().evidence(&root).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
