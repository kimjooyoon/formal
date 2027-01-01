use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{KeyPair, ML_DSA_87_SIGNING, PqdsaKeyPair};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash(bytes: &[u8]) -> String {
    hex(digest(&SHA256, bytes).as_ref())
}

fn pack(dir: &Path, args: &[&str], draft: &Value) -> Result<Value, Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_formal"));
    let mut child = cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("FORMAL_ROOT", dir)
        .env("XDG_CACHE_HOME", dir)
        .current_dir(dir)
        .arg("pack")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    if !draft.is_null() {
        child.stdin.take().unwrap().write_all(draft.to_string().as_bytes()).unwrap();
    }
    let result = child.wait_with_output().unwrap();
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    if !result.status.success() {
        assert!(report["error"].is_string());
        return Err(report);
    }
    assert_eq!(report["publish"], false);
    assert_eq!(report["published"], false);
    assert_eq!(report["pq_authorized"], false);
    assert_eq!(report["authority"], json!([]));
    Ok(report)
}

#[test]
fn tool_and_prover_draft_evidence_binds_the_external_pin_and_exact_readback() {
    let root = std::env::temp_dir().join(format!("draft-evidence-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let key = PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &[1; 32]).unwrap();
    let other = PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &[2; 32]).unwrap();
    let pin = hex(key.public_key().as_ref());
    let mut previous = String::new();
    for (stage, verify, folder) in [("--pair", "--draft", "provers"), ("--tool", "--tool-draft", "tool")] {
        let dir = root.join(folder);
        fs::create_dir(&dir).unwrap();
        if stage == "--pair" {
            for platform in ["linux-x86_64", "macos-aarch64"] {
                let file = format!("{platform}.tar.gz");
                fs::write(dir.join(&file), platform).unwrap();
                let receipt = json!({"package":format!("target/{file}"),"sha256":hash(platform.as_bytes())});
                fs::write(dir.join(format!("{platform}.json")), receipt.to_string()).unwrap();
            }
        } else {
            let name = format!("formal-{SHA}-Linux-X64");
            fs::write(dir.join(&name), b"test").unwrap();
            fs::write(dir.join(format!("{name}.sha256")), format!("{}  {name}\n", hash(b"test"))).unwrap();
        }
        let staged = pack(&root, &[stage, folder, SHA], &Value::Null).unwrap();
        let mut assets = staged["assets"].as_array().unwrap().clone();
        let mut expected = Vec::new();
        for (index, asset) in assets.iter_mut().enumerate() {
            asset["state"] = json!("uploaded");
            asset["id"] = json!(index + 1);
            expected.push(json!([index + 1, asset["name"], asset["size"], asset["digest"]]));
        }
        assets.reverse();
        let draft = json!({"id":7,"tag_name":staged["tag"],"target_commitish":SHA,"assets":assets,
            "draft":true,"prerelease":false,"evidence_verified":true,"authority":["publish"]});
        let check =
            |proof: &[&str], draft: &Value| pack(&root, &[&[verify, folder, SHA, "7"][..], proof].concat(), draft);
        let plain = check(&[], &draft).unwrap();
        assert!(plain.get("evidence_verified").is_none());
        let record = check(&["--message-v1", &pin], &draft).unwrap();
        assert_eq!(record["evidence_verified"], false);
        let fingerprint = hash(key.public_key().as_ref());
        let message = json!(["kimjooyoon/formal draft 1 ML-DSA-87", fingerprint, [7, staged["tag"], SHA, expected]]);
        assert_eq!(record["evidence_message"], message.to_string());
        let mut signature = vec![0; 4627];
        assert_eq!(key.sign(message.to_string().as_bytes(), &mut signature).unwrap(), signature.len());
        let sig = hex(&signature);
        let proof = ["--ml-dsa-87-v1", &pin, &sig];
        let good = check(&proof, &draft).unwrap();
        assert_eq!(good["evidence_verified"], true);
        assert_eq!(good["evidence_key_sha256"], fingerprint);
        assert_eq!(good["evidence_suite"], "kimjooyoon/formal draft 1 ML-DSA-87");
        let mut changed = draft.clone();
        changed["assets"][0]["id"] = json!(99);
        assert_eq!(check(&proof, &changed).unwrap_err()["error"], "draft_signature");
        changed["assets"][0]["size"] = json!(0);
        assert_eq!(check(&proof, &changed).unwrap_err()["error"], "draft_asset");
        signature[0] ^= 1;
        for bad in [
            ["--ml-dsa-87-v1", &pin, &hex(&signature)],
            ["--ml-dsa-87-v1", &pin, &previous],
            ["--ml-dsa-87-v1", &pin, &sig[..6618]],
            ["--ml-dsa-87-v1", &hex(other.public_key().as_ref()), &sig],
            ["--ml-dsa-87-v1", &"0".repeat(5184), &sig],
            ["--ml-dsa-87-v1", &pin.to_uppercase(), &sig],
            ["--ml-dsa-65-v1", &pin, &sig],
            ["--ml-dsa-87-v2", &pin, &sig],
        ] {
            assert!(check(&bad, &draft).is_err());
        }
        assert!(check(&["--ml-dsa-87-v1", &pin], &draft).is_err());
        previous = sig;
    }
    fs::remove_dir_all(root).unwrap();
}
