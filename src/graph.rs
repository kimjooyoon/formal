use crate::Result;
use serde::{Deserialize, Serialize};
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
                || [&n.inputs, &n.out, &n.guard, &n.src, &n.test].iter().any(|xs| !unique(xs))
            {
                return Err(format!("{FILE}: invalid node {}", n.id).into());
            }
            // File order is topological. No recursion or second ordering is needed.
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

pub fn query(ids: &[&str]) -> Result<String> {
    let graph = Graph::read(&fs::read_to_string(FILE)?)?;
    match ids {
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
    let boot = serde_json::json!({"graph":FILE,"roots":g.roots,"list":"cargo formal graph --list","select":"cargo formal graph ID...","in":"all prerequisite IDs","out":"result types","order":"dependencies first","execution":"none"});
    let readme = format!("# {}\n\n```json\n{boot}\n```", g.repo);
    let agents = "Use `cargo formal graph --list` then `cargo formal graph ID...`. Inspect guards before acting. Edit spec/graph.json and run `cargo formal gen`. Write tools in Rust. After edits pipe `checks` to a fresh `cargo formal query -`, run checks and measurements argv in their repos, then `cargo formal ship MESSAGE`.";
    for (file, body) in [("README.md", readme.as_str()), ("AGENTS.md", agents), ("CLAUDE.md", "@AGENTS.md")] {
        let text = format!("<!-- Generated by `cargo formal gen` from {FILE}. -->\n\n{body}\n");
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
