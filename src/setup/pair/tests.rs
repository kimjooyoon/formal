use super::*;
use crate::tests::folder;
use std::os::unix::fs::symlink;

const SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";

fn write(dir: &Path, platform: &str, bytes: &[u8]) {
    let name = format!("{platform}.tar.gz");
    let file = dir.join(&name);
    fs::write(&file, bytes).unwrap();
    let record = json!({"package":format!("target/{name}"),"sha256":sum(&file).unwrap()});
    fs::write(dir.join(format!("{platform}.json")), record.to_string()).unwrap();
}

fn build(name: &str) -> std::path::PathBuf {
    let dir = folder(name);
    for (platform, ..) in PLATFORMS {
        write(&dir, platform, platform.as_bytes());
    }
    dir
}

#[test]
fn pair_requires_two_distinct_reproducible_digests() {
    let dir = build("prover-pair");
    let good = staged(&dir, SHA).unwrap();
    assert_eq!(good["assets"].as_array().unwrap().len(), 2);
    assert_eq!(good["draft_verified"], false);
    assert_eq!(good["pq_authorized"], false);
    assert_eq!(inspect(&["--pair", dir.to_str().unwrap(), SHA]).unwrap(), good);
    for wrong in ["", "main", &SHA.to_uppercase(), &"0".repeat(40)] {
        assert!(staged(&dir, wrong).is_err());
    }
    let a = PLATFORMS[0].0;
    let b = PLATFORMS[1].0;
    let file = dir.join(format!("{a}.tar.gz"));
    let record = dir.join(format!("{a}.json"));
    fs::write(dir.join("other"), b"").unwrap();
    assert!(staged(&dir, SHA).is_err());
    fs::remove_file(dir.join("other")).unwrap();
    fs::write(&file, b"changed").unwrap();
    assert!(staged(&dir, SHA).is_err());
    write(&dir, a, b.as_bytes());
    assert!(staged(&dir, SHA).is_err());
    write(&dir, a, a.as_bytes());
    fs::copy(dir.join(format!("{b}.json")), &record).unwrap();
    assert!(staged(&dir, SHA).is_err());
    fs::write(&record, vec![b' '; META as usize + 1]).unwrap();
    assert!(staged(&dir, SHA).is_err());
    fs::remove_file(&record).unwrap();
    assert!(staged(&dir, SHA).is_err());
    write(&dir, a, a.as_bytes());
    fs::remove_file(&file).unwrap();
    symlink(dir.join(format!("{b}.tar.gz")), &file).unwrap();
    assert!(staged(&dir, SHA).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn readback_binds_each_uploaded_asset_to_the_draft() {
    let dir = build("prover-draft");
    let pair = staged(&dir, SHA).unwrap();
    let mut assets = pair["assets"].as_array().unwrap().clone();
    for (i, item) in assets.iter_mut().enumerate() {
        item["state"] = json!("uploaded");
        item["id"] = json!(i + 1);
    }
    assets.reverse();
    let draft = json!({"id":7,"tag_name":pair["tag"],"target_commitish":SHA,"assets":assets,
      "draft":true,"prerelease":false,"unrelated":null});
    let check = |id: &str, input: &str| verify(pair.clone(), id, input.as_bytes(), &[]);
    let input = draft.to_string();
    let result = check("7", &input).unwrap();
    assert_eq!(result["draft_verified"], true);
    assert_eq!(result["draft_id"], 7);
    assert_eq!(result["published"], false);
    assert_eq!(result["authority"], json!([]));
    assert_eq!(result["pq_authorized"], false);
    for id in ["", "0", "07", "8", "+7"] {
        assert!(check(id, &input).is_err());
    }
    for (path, value) in [
        ("/draft", json!(false)),
        ("/prerelease", json!(true)),
        ("/tag_name", json!("tools")),
        ("/target_commitish", json!("checker")),
        ("/assets/0/id", json!(1)),
        ("/assets/1/id", json!(0)),
        ("/assets/0/state", json!("starter")),
        ("/assets/1/name", assets[0]["name"].clone()),
        ("/assets/0/digest", assets[1]["digest"].clone()),
        ("/assets/1/digest", Value::Null),
        ("/assets/1/size", json!(0)),
        ("/assets", json!([assets[0]])),
        ("/assets", json!([assets[0], assets[1], assets[1]])),
    ] {
        let mut changed = draft.clone();
        *changed.pointer_mut(path).unwrap() = value;
        assert!(check("7", &changed.to_string()).is_err(), "{path}");
    }
    assert!(check("7", &input.replacen('{', "{\"id\":8,", 1)).is_err());
    assert!(check("7", &(input + &" ".repeat(META as usize))).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn push_can_only_stage_and_verify() {
    let provers = include_str!("../../../.github/workflows/provers.yml");
    let tool = include_str!("../../../.github/workflows/tool.yml");
    for workflow in [provers, tool] {
        assert_eq!(workflow.matches("permissions:").count(), 1);
        assert!(workflow.contains("contents: read"));
        for refused in [
            "write",
            "token",
            "TOKEN",
            "release create",
            "release upload",
            "publish:",
            "gh api",
            "draft=false",
            "--clobber",
            "delete-asset",
            "release delete",
            "|| true",
            "workflow_dispatch",
        ] {
            assert!(!workflow.contains(refused), "{refused}");
        }
        assert_eq!(workflow.matches("persist-credentials: false").count(), workflow.matches("runs-on:").count());
    }
    assert!(tool.contains("branches: [main]"));
    assert!(tool.contains("cargo build --locked --release"));
    assert!(tool.contains("sha256sum \"$name\" > \"$name.sha256\""));
    assert!(tool.contains("formal pack --tool target/tool \"$GITHUB_SHA\""));
    assert!(!tool.contains("upload-artifact"));
    let (build, verify) = provers.split_once("\n  verify:\n").unwrap();
    assert!(provers.contains("branches: [checker]"));
    for stage in [build, verify] {
        assert!(stage.contains("github.ref == 'refs/heads/checker'"));
        assert!(stage.contains("git ls-remote --exit-code https://github.com/kimjooyoon/formal.git refs/heads/main"));
        assert!(stage.contains("test \"$reviewed\" = \"$(printf '%s\\trefs/heads/main' \"$GITHUB_SHA\")\""));
    }
    assert!(build.contains("cargo formal check --fresh\n"));
    assert!(build.contains("actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02"));
    assert_eq!(verify.matches("actions/download-artifact@634f93cb2916e3fdff6788551b99b062d0335ce0").count(), 2);
    assert!(verify.contains("needs: build"));
    assert!(verify.contains("cargo formal pack --pair target/provers \"$GITHUB_SHA\""));
    for (platform, ..) in PLATFORMS {
        assert!(build.contains(&format!("platform: {platform}\n")));
        assert!(verify.contains(&format!("name: prover-${{{{ github.run_attempt }}}}-{platform}\n")));
    }
}

#[test]
fn tool_pin_cannot_drift_or_be_appended_to() {
    let dir = folder("published-tool");
    let name = format!("formal-{SHA}-Linux-X64");
    let file = dir.join(&name);
    let record = dir.join(format!("{name}.sha256"));
    fs::write(&file, b"synthetic").unwrap();
    let hash = sum(&file).unwrap();
    fs::write(&record, format!("{hash}  {name}\n")).unwrap();
    let proof = tool(&dir, SHA).unwrap();
    assert_eq!(proof["tag"], format!("tool-{SHA}"));
    assert_eq!(proof["assets"][0]["digest"], format!("sha256:{hash}"));
    assert!(staged(&dir, SHA).is_err());
    assert!(tool(&dir, &"a".repeat(40)).is_err());
    fs::write(&record, format!("{hash}  {name}\n{hash}  other\n")).unwrap();
    assert!(tool(&dir, SHA).is_err());
    fs::write(&record, format!("{hash}  {name}\n")).unwrap();
    fs::write(&file, b"another").unwrap();
    assert!(tool(&dir, SHA).is_err());
    fs::remove_dir_all(dir).unwrap();
}
