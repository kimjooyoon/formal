use super::{FILE, Graph, Node, Path, Result, Value, fault, fs, json};

pub(super) fn entry(graph: &Graph, root: &Path) -> Result<Value> {
    let mut links = json!({"entry":{"href":"formal:graph","argv":["cargo","formal"]},"source":{"href":FILE}});
    let mut reads = Vec::new();
    for node in graph.nodes.iter().filter(|node| node.op == "read_one") {
        let Some(read) = read_one(node, root) else {
            return Err(fault!("invalid_read_one", "file":FILE,"node":node.id));
        };
        reads.push(read);
    }
    if let [read] = reads.as_slice() {
        links["read_one"] = read.clone();
    }
    Ok(json!({"_links":links}))
}

fn relative(root: &Path, name: &str) -> Option<std::path::PathBuf> {
    if name.len() > 256 || !name.ends_with(".json") {
        return None;
    }
    let mut path = root.to_owned();
    for p in name.split('/') {
        if p.is_empty() || p.starts_with('.') || !p.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) {
            return None;
        }
        path.push(p);
        if fs::symlink_metadata(&path).ok()?.is_symlink() {
            return None;
        }
    }
    Some(path)
}

fn read_one(node: &Node, root: &Path) -> Option<Value> {
    let example = node.example.as_ref()?;
    let version = example["v"].as_str()?;
    let file = example["file"].as_str()?;
    let path = relative(root, file)?;
    let size = example["bytes"].as_u64()?;
    let pin = example["sha256"].as_str()?;
    let pointer = example["pointer"].as_str()?;
    let schema = example["schema"].as_str()?;
    let [lo, hi] = example["i"].as_array()?.as_slice() else {
        return None;
    };
    let (lo, hi) = (lo.as_u64()?, hi.as_u64()?);
    let required =
        ["operator_only", "sha256_required", "unknown_hold", "no_execution", "no_submission", "no_authority"];
    if !node.out.iter().any(|s| s == version)
        || version.len() > 80
        || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || node.guard.len() != required.len()
        || required.iter().any(|s| !node.guard.iter().any(|g| g == s))
        || example["otherwise"] != "hold"
        || lo > hi
        || hi - lo >= 64
        || pointer.len() > 256
        || schema.len() > 256
        || !schema.starts_with('/')
        || !pointer.starts_with('/')
        || !pointer.ends_with("/{i}")
        || pointer.matches("{i}").count() != 1
        || pin.len() != 64
        || !(1..=65536).contains(&size)
    {
        return None;
    }
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() != size {
        return None;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(&path).ok()?.take(size + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != size || !matches_digest(&bytes, pin) {
        return None;
    }
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    let items = doc.pointer(pointer.strip_suffix("/{i}")?)?.as_array()?;
    if doc["v"] != version
        || doc.pointer(schema)?.is_null()
        || hi >= items.len() as u64
        || doc.get("authority").is_some_and(|v| v != "none")
        || doc.get("audience").is_some_and(|v| v != "software_agent_operator")
        || ["send", "run", "pay", "install"].iter().any(|k| doc.get(*k).is_some_and(|v| v != false))
    {
        return None;
    }
    Some(json!({"node":node.id,"href":file,"bytes":size,"sha256":pin,"v":version,"guard":required}))
}

fn matches_digest(bytes: &[u8], pin: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("shasum").args(["-a", "256"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
    else {
        return false;
    };
    let sent = child.stdin.take().is_some_and(|mut stream| stream.write_all(bytes).is_ok());
    let Ok(output) = child.wait_with_output() else {
        return false;
    };
    sent && output.status.success() && output.stdout.split(|c| c.is_ascii_whitespace()).next() == Some(pin.as_bytes())
}
