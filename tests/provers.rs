use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

const SHA: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
const SCRIPT: &str = include_str!("provers/draft.sh");
const GH: &str = r#"
fixture_api() {
    case "$*" in
        "api repos/kimjooyoon/formal/git/matching-refs/"*)
            [[ "$stop" != ref ]] || { echo 1; return; }
            [[ "$stop" != refs_cut ]] || { echo 0; return 1; }
            if [[ "$stop" == race && -s calls ]]; then echo 1; return; fi
            echo 0;;
        "api --paginate "*)
            [[ "$stop" != offline ]] || return 1
            if [[ "$stop" == exists ]]; then echo before; echo "$tag"; echo after; else echo other; fi;;
        "release create $tag --draft --target $GITHUB_SHA "*" $expected_files")
            echo draft >> calls
            [[ "$stop" != upload ]];;
        "release view $tag --json databaseId --template "*)
            if [[ "$stop" == id ]]; then echo invalid; else echo 488830692; fi;;
        "api repos/kimjooyoon/formal/releases/488830692")
            echo read >> calls
            echo "$record"
            [[ "$stop" != interrupted ]];;
        "api --method PATCH repos/kimjooyoon/formal/releases/488830692 -F draft=false -f make_latest=false --silent")
            echo publish >> calls;;
        *) return 1;;
    esac
}
"#;

#[test]
fn only_a_complete_readback_allows_one_simulated_publish() {
    let dir = std::env::temp_dir().join(format!("formal-draft-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    for sub in ["src", "target/provers", "target/tool", "target/release", "bin"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for program in ["env", "sed", "grep", "shasum"] {
        symlink(format!("/usr/bin/{program}"), dir.join("bin").join(program)).unwrap();
    }
    symlink(env!("CARGO_BIN_EXE_formal"), dir.join("target/release/formal")).unwrap();
    fs::write(dir.join("src/rules.rs"), include_str!("../src/rules.rs")).unwrap();
    let staged = dir.join("target/provers");
    for platform in ["linux-x86_64", "macos-aarch64"] {
        let name = format!("{platform}.tar.gz");
        let file = staged.join(&name);
        fs::write(&file, platform).unwrap();
        let hash = Command::new("shasum").args(["-a", "256"]).arg(&file).output().unwrap();
        let hash = String::from_utf8(hash.stdout).unwrap();
        let record = json!({"package":format!("target/{name}"),"sha256":hash.split_whitespace().next().unwrap()});
        fs::write(staged.join(format!("{platform}.json")), record.to_string()).unwrap();
    }
    let tool = format!("formal-{SHA}-Linux-X64");
    let file = dir.join("target/tool").join(&tool);
    fs::write(&file, b"synthetic executable").unwrap();
    let hash = Command::new("shasum").args(["-a", "256"]).arg(&file).output().unwrap();
    let hash = String::from_utf8(hash.stdout).unwrap();
    fs::write(file.with_extension("sha256"), format!("{}  {tool}\n", hash.split_whitespace().next().unwrap())).unwrap();
    let run = |program: &str| {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .current_dir(&dir)
            .env("PATH", dir.join("bin"))
            .env("FORMAL_ROOT", &dir)
            .env("XDG_CACHE_HOME", &dir)
            .env("GITHUB_SHA", SHA)
            .env("GITHUB_REPOSITORY", "kimjooyoon/formal");
        cmd
    };
    for (kind, flag, branch, files) in [
        ("provers", "--pair", "checker", "target/provers/linux-x86_64.tar.gz target/provers/macos-aarch64.tar.gz"),
        ("tool", "--tool", "main", &*format!("target/tool/{tool}")),
    ] {
        let pair = run("target/release/formal").args(["pack", flag, &format!("target/{kind}"), SHA]).output().unwrap();
        let pair: Value = serde_json::from_slice(&pair.stdout).unwrap();
        assert_eq!(pair["target"], SHA);
        assert_eq!(pair["publish"], false);
        assert_eq!(pair["authority"], json!([]));
        let mut assets = pair["assets"].clone();
        for (i, asset) in assets.as_array_mut().unwrap().iter_mut().enumerate() {
            asset["id"] = json!(i + 1);
            asset["state"] = json!("uploaded");
        }
        for (stop, expected) in [
            ("scope", ""),
            ("ref", ""),
            ("refs_cut", ""),
            ("exists", ""),
            ("offline", ""),
            ("upload", "draft\n"),
            ("id", "draft\n"),
            ("mismatch", "draft\nread\n"),
            ("interrupted", "draft\nread\n"),
            ("race", "draft\nread\n"),
            ("ok", "draft\nread\npublish\n"),
        ] {
            let mut record = json!({"id":488830692,"draft":true,"prerelease":false,"tag_name":pair["tag"],
            "target_commitish":SHA,"assets":assets});
            if stop == "mismatch" {
                record["assets"][0]["size"] = json!(1);
            }
            fs::write(dir.join("calls"), "").unwrap();
            let out = run("/bin/bash")
                .args(["-c", &format!("{GH}\n{SCRIPT}"), "draft.sh", kind])
                .env("expected_files", files)
                .env("GITHUB_REF", format!("refs/heads/{}", if stop == "scope" { "work/check" } else { branch }))
                .env("record", record.to_string())
                .env("stop", stop)
                .output()
                .unwrap();
            assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), expected, "{stop}: {out:?}");
            assert_eq!(out.status.success(), stop == "ok", "{stop}: {out:?}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
