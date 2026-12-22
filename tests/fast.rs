use std::{fs, process::Command};

#[test]
fn aliases_respect_build_inputs_and_target_overrides() {
    let root = std::env::temp_dir().join(format!("formal fast inputs {}", std::process::id()));
    fs::create_dir_all(root.join(".cargo")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let root = root.canonicalize().unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2024\"\n").unwrap();
    fs::write(root.join(".cargo/config.toml"), "[alias]\nmarket = \"run --quiet --release --package fixture --\"\n")
        .unwrap();
    let source = |expr: &str| {
        fs::write(root.join("src/main.rs"),format!(r#"fn main(){{println!("{{}} {{}}",{},std::env::current_exe().unwrap().canonicalize().unwrap().display());}}"#,expr)).unwrap()
    };
    let run = |exe: &str, custom: bool, version: &str| {
        let mut cmd = Command::new(exe);
        for key in
            ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"]
        {
            cmd.env_remove(key);
        }
        if custom {
            cmd.env("CARGO_TARGET_DIR", root.join("other target"));
        }
        let output = cmd
            .current_dir(&root)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("FIXTURE_VERSION", version)
            .arg("market")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let check = |custom, version: &str| {
        let got = run(env!("CARGO_BIN_EXE_formal"), custom, version);
        assert_eq!(got, run("cargo", custom, version));
        got
    };
    let stamp = root.join("target/release/fixture.fast");
    source("123");
    check(true, "A");
    assert!(!stamp.exists());
    check(false, "A");
    check(false, "A");
    let before = fs::read(&stamp).unwrap();
    assert!(check(true, "A").contains("other target"));
    assert_eq!(fs::read(&stamp).unwrap(), before);
    check(false, "A");
    for expr in [r#"env!("FIXTURE_VERSION")"#, r#"option_env! ("FIXTURE_VERSION").unwrap()"#] {
        source(expr);
        for version in ["secret-A", "secret-B"] {
            assert!(check(false, version).starts_with(version));
            assert!(check(true, version).starts_with(version));
            assert_eq!(fs::read(&stamp).unwrap(), before);
        }
    }
    fs::remove_dir_all(root).unwrap();
}
