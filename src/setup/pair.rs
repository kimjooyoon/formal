use super::{PLATFORMS, Path, Result, Value, fault, fs, json, rules, sum};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ML_DSA_87, ParsedPublicKey};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::Read;

const META: u64 = 65536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    package: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    state: String,
    digest: String,
    size: u64,
}

#[derive(Deserialize)]
struct Draft {
    id: u64,
    tag_name: String,
    target_commitish: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

fn commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) && s.bytes().any(|b| b != b'0')
}

fn size(path: &Path, limit: u64) -> Result<u64> {
    let m = path.symlink_metadata()?;
    if !m.is_file() || !(1..=limit).contains(&m.len()) {
        return Err(fault!("package_size"));
    }
    Ok(m.len())
}

fn staged(dir: &Path, revision: &str) -> Result<Value> {
    if !commit(revision) || !commit(rules::RATTLE_COMMIT) || !dir.symlink_metadata()?.is_dir() {
        return Err(fault!("package_scope"));
    }
    let mut assets = Vec::new();
    let mut digests = BTreeSet::new();
    if fs::read_dir(dir)?.count() != 2 * PLATFORMS.len() {
        return Err(fault!("package_count"));
    }
    for (platform, ..) in PLATFORMS {
        let name = format!("{platform}.tar.gz");
        let file = dir.join(&name);
        let record = dir.join(format!("{platform}.json"));
        size(&record, META)?;
        let receipt: Receipt = serde_json::from_slice(&fs::read(record)?).map_err(|_| fault!("package_record"))?;
        let n = size(&file, (2 << 30) - 1)?;
        let hash = sum(&file)?;
        if receipt.package != format!("target/{name}") || receipt.sha256 != hash || !digests.insert(hash.clone()) {
            return Err(fault!("package_mismatch", "platform": platform));
        }
        assets.push(json!({"name":name,"size":n,"digest":format!("sha256:{hash}")}));
    }
    Ok(plan(format!("checker-{}", rules::RATTLE_COMMIT), revision, assets))
}

fn plan(tag: String, revision: &str, assets: Vec<Value>) -> Value {
    json!({"tag":tag,"target":revision,"assets":assets,
        "draft_verified":false,"published":false,"pq_authorized":false,"authority":[],
        "publish":false,"requires":["reviewed_release_decision","authenticated_release_authority"]})
}

fn tool(dir: &Path, revision: &str) -> Result<Value> {
    if !commit(revision) || !dir.symlink_metadata()?.is_dir() || fs::read_dir(dir)?.count() != 2 {
        return Err(fault!("tool_scope"));
    }
    let name = format!("formal-{revision}-Linux-X64");
    let binary = dir.join(&name);
    let record = dir.join(format!("{name}.sha256"));
    let n = size(&binary, (2 << 30) - 1)?;
    size(&record, META)?;
    let hash = sum(&binary)?;
    if fs::read_to_string(record)? != format!("{hash}  {name}\n") {
        return Err(fault!("tool_mismatch"));
    }
    let asset = json!({"name":name,"size":n,"digest":format!("sha256:{hash}")});
    Ok(plan(format!("tool-{revision}"), revision, vec![asset]))
}

fn verify(mut pair: Value, id: &str, input: impl Read, proof: &[&str]) -> Result<Value> {
    let id = id.parse::<u64>().ok().filter(|v| *v != 0 && v.to_string() == id).ok_or(fault!("draft_id"))?;
    let mut bytes = Vec::new();
    input.take(META + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > META {
        return Err(fault!("draft_limit"));
    }
    let draft: Draft = serde_json::from_slice(&bytes).map_err(|_| fault!("draft_record"))?;
    if draft.id != id
        || draft.tag_name != pair["tag"]
        || draft.target_commitish != pair["target"]
        || !draft.draft
        || draft.prerelease
    {
        return Err(fault!("draft_scope"));
    }
    let expected = pair["assets"].as_array().ok_or(fault!("package_count"))?;
    if draft.assets.len() != expected.len() || expected.is_empty() {
        return Err(fault!("draft_count"));
    }
    let mut ids = BTreeSet::new();
    let mut assets = Vec::new();
    for wanted in expected {
        let item = draft.assets.iter().find(|item| item.name == wanted["name"]).ok_or(fault!("draft_name"))?;
        if item.state != "uploaded"
            || item.digest != wanted["digest"]
            || item.size != wanted["size"]
            || item.id == 0
            || !ids.insert(item.id)
        {
            return Err(fault!("draft_asset"));
        }
        assets.push((item.id, &item.name, item.size, &item.digest));
    }
    pair["draft_verified"] = json!(true);
    pair["draft_id"] = json!(id);
    if !proof.is_empty() {
        let subject = (id, &draft.tag_name, &draft.target_commitish, assets);
        evidence(&mut pair, &subject, proof)?;
    }
    Ok(pair)
}

const SUITE: &str = "kimjooyoon/formal draft 1 ML-DSA-87";

fn raw(hex: &str, length: usize) -> Result<Vec<u8>> {
    if hex.len() != length * 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(fault!("draft_encoding"));
    }
    (0..hex.len()).step_by(2).map(|at| Ok(u8::from_str_radix(&hex[at..at + 2], 16)?)).collect()
}

// The caller pins the key outside the draft. An attested readback has no release authority.
fn evidence(pair: &mut Value, subject: &impl serde::Serialize, proof: &[&str]) -> Result<()> {
    let (pin, signature) = match proof {
        ["--message-v1", pin] => (pin, None),
        ["--ml-dsa-87-v1", pin, sig] => (pin, Some(*sig)),
        _ => return Err(fault!("package_args")),
    };
    let bytes = raw(pin, 2592)?;
    if bytes.iter().all(|&b| b == 0) {
        return Err(fault!("draft_pin"));
    }
    let key = ParsedPublicKey::new(&ML_DSA_87, &bytes).map_err(|_| fault!("draft_pin"))?;
    let fingerprint: String = digest(&SHA256, &bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let message = serde_json::to_string(&(SUITE, &fingerprint, subject))?;
    if let Some(signature) = signature {
        key.verify_sig(message.as_bytes(), &raw(signature, 4627)?).map_err(|_| fault!("draft_signature"))?;
    } else {
        pair["evidence_message"] = json!(message);
    }
    pair["evidence_suite"] = json!(SUITE);
    pair["evidence_key_sha256"] = json!(fingerprint);
    pair["evidence_verified"] = json!(signature.is_some());
    Ok(())
}

pub(super) fn inspect(args: &[&str]) -> Result<Value> {
    match args {
        ["--pair", dir, sha] => staged(Path::new(dir), sha),
        ["--draft", dir, sha, id, proof @ ..] => {
            verify(staged(Path::new(dir), sha)?, id, std::io::stdin().lock(), proof)
        }
        ["--tool", dir, sha] => tool(Path::new(dir), sha),
        ["--tool-draft", dir, sha, id, proof @ ..] => {
            verify(tool(Path::new(dir), sha)?, id, std::io::stdin().lock(), proof)
        }
        _ => Err(fault!("package_args")),
    }
}

#[cfg(test)]
mod tests;
