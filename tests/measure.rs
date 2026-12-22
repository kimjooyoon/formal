use std::fs;
use std::path::Path;
use std::process::Command;

fn run(folder: &Path, program: &str, args: &[&str]) -> String {
    let output = Command::new(program).current_dir(folder).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{args:?}: {text}{}", String::from_utf8_lossy(&output.stderr));
    text
}

fn git(folder: &Path, args: &[&str]) {
    run(folder, "git", &[&["-c", "user.name=test", "-c", "user.email=test@localhost"], args].concat());
}

fn commit(folder: &Path) {
    git(folder, &["add", "."]);
    git(folder, &["commit", "-q", "-m", "a change"]);
}

#[test]
fn what_got_worse_is_seen() {
    let around = std::env::temp_dir().join(format!("formal-measure-{}", std::process::id()));
    _ = fs::remove_dir_all(&around);
    fs::create_dir_all(&around).unwrap();
    let around = around.canonicalize().unwrap();
    let [near, here] = ["near", "here"].map(|name| {
        let folder = around.join(name);
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(folder.join(".gitignore"), "target\n").unwrap();
        git(&folder, &["init", "-q", "-b", "main"]);
        git(&folder, &["remote", "add", "origin", &format!("file://{}/public/{name}", around.display())]);
        folder
    });
    let package = |name: &str, rest: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n{rest}")
    };
    let theirs = |cost: u32| fs::write(near.join("src/lib.rs"), format!("pub const COST: u32 = {cost};\n")).unwrap();
    let ours = |more: u32| {
        let print = format!("println!(\"measured cost {{}} ms\", near::COST + {more});");
        fs::write(here.join("src/lib.rs"), format!("#[test]\n#[ignore]\nfn cost() {{\n    {print}\n}}\n")).unwrap();
    };
    fs::write(near.join("Cargo.toml"), package("near", "")).unwrap();
    theirs(10);
    commit(&near);
    run(&around, "git", &["clone", "-q", "--bare", "near", "public/near"]);
    let uses = format!("\n[dependencies]\nnear = {{ git = \"file://{}/public/near\" }}\n", around.display());
    fs::write(here.join("Cargo.toml"), package("here", &uses)).unwrap();
    ours(0);
    run(&here, "cargo", &["generate-lockfile"]);
    commit(&here);

    let cache = format!("XDG_CACHE_HOME={}", around.join("cache").display());
    let measure = || {
        let args = [&*cache, env!("CARGO_BIN_EXE_formal"), "measure", "cost", "HEAD"];
        run(&here, "env", &args).trim().to_string()
    };
    assert_eq!(measure(), "cost: 10 ms, as before (10)");
    theirs(20);
    assert_eq!(measure(), "cost: 20 ms, WORSE (10)", "the other one got worse");
    theirs(10);
    ours(10);
    assert_eq!(measure(), "cost: 20 ms, WORSE (10)", "this one did");
    commit(&here);
    ours(0);
    assert_eq!(measure(), "cost: 10 ms, better (20)");
    let fixture = |text: &str| {
        fs::write(here.join("src/lib.rs"), format!("#[test] #[ignore] fn cost() {{println!({text:?})}}")).unwrap()
    };
    fixture("measured wake 2 ms\nmeasured rss 40 bytes\nanswered q = yes\nanswered q = yes");
    commit(&here);
    fixture("measured wake 1500 us\nanswered q = yes");
    assert_eq!(
        measure(),
        "wake: 1500 us, unit changed (2 ms)\nmetrics: 1 missing [rss (1)]\nanswers: 1 the same, 0 OTHERS, 0 new\nanswers: 1 missing [q (1)]"
    );
    fs::remove_dir_all(&around).unwrap();
}
