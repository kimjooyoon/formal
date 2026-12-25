use std::process::Command;

use super::*;

#[test]
fn a_worktree_sees_the_siblings_of_its_main_checkout() {
    let place = Place::new("worktree", 2);
    git(&place.0.join("lower"), &["worktree", "add", "-q", "-b", "work/try", ".worktrees/try"]);
    let place_of = |repo: &str| {
        drop(place.open_in(repo));
        let mut call = Command::new(env!("CARGO_BIN_EXE_formal"));
        let done =
            call.current_dir(place.0.join(repo)).envs(place.envs()).env_remove("FORMAL_ROOT").arg("unused").output();
        let said: Value = serde_json::from_slice(&done.unwrap().stdout).unwrap();
        said["unused"].as_array().unwrap().iter().map(|row| row[1].clone()).collect::<Vec<_>>()
    };
    let main = place_of("lower");
    assert!(main.contains(&json!("fees::alone")) && !main.contains(&json!("fees::twice")), "{main:?}");
    assert_eq!(place_of("lower/.worktrees/try"), main);

    place.edit("lower/.worktrees/try/src/fees.rs", "n * 5", "n * 7");
    place.edit("upper/src/page0.rs", "words", "others");
    let mut session = place.open_in("lower/.worktrees/try");
    assert!(session.ask("show fee").said().contains("n * 7"));
    assert_eq!(rows(&session.ask("bundle fee").answer()["tests"]).len(), 2, "tests of the sibling");
    assert_eq!(session.ask("checks").answer()["files"], serde_json::json!(["lower/src/fees.rs"]), "its own edits");
}
