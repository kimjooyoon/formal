use super::*;
use std::collections::BTreeSet;

const ADDED: &str = "added_for_the_measurement";

type Edit = (&'static str, fn(&Place), &'static [&'static str]);

const EDITS: [Edit; 9] = [
    ("nothing", |_| (), &[]),
    ("a body below", |place| place.edit("lower/src/fees.rs", "n * 5", "n * 5 + 1"), &["lower"]),
    ("a comment below", |place| place.edit("lower/src/fees.rs", "What is", "What was"), &["lower"]),
    ("a private function below", |place| append(place, "lower/src/fees.rs", "fn own() {}"), &["lower"]),
    ("a test below", |place| append(place, "lower/src/fees.rs", "#[test]\nfn right() {\n    own();\n}"), &["lower"]),
    ("a public function below", |place| append(place, "lower/src/fees.rs", "pub fn new() {}"), &["lower", "upper"]),
    (
        "a signature below",
        |place| place.edit("lower/src/fees.rs", "twice(n: u64)", "twice(m: u64)"),
        &["lower", "upper"],
    ),
    ("a body above", |place| place.edit("upper/src/page0.rs", "words", "others"), &["upper"]),
    ("the tool", |place| append(place, "formal/src/lib.rs", "pub fn more() {}"), &["formal"]),
];

fn append(place: &Place, file: &str, more: &str) {
    let text = fs::read_to_string(place.0.join(file)).unwrap();
    place.write(file, &format!("{text}\n{more}\n"));
}

// Which repositories were indexed for the answers since the last time.
fn indexed(session: &mut Session) -> Vec<String> {
    session.ask("phases").answer()["indexed"].as_object().unwrap().keys().cloned().collect()
}

#[test]
fn an_edit_indexes_again_only_what_can_see_it() {
    let place = Place::new("index", 2);
    let (tool, builds) = (place.0.join("formal"), place.0.join("cache/formal/builds"));
    place.write("formal/src/lib.rs", "");
    place.write("formal/index.scip", "");
    place.write("formal/Cargo.lock", "version = 4\n");
    place.write("formal/.gitignore", "target\nindex.scip\n");
    git(&tool, &["init", "-q", "-b", "main"]);
    git(&tool, &["remote", "add", "origin", "https://github.com/owner/formal"]);
    fs::write(&builds, format!("{}{}\n", fs::read_to_string(&builds).unwrap(), tool.display())).unwrap();
    for repo in ["lower", "upper"] {
        let used = "[[package]]\nname = \"formal\"\nsource = \"git+https://github.com/owner/formal#1\"";
        append(&place, &format!("{repo}/Cargo.lock"), used);
        git(&place.0.join(repo), &["commit", "-qam", "use the tool"]);
    }
    // As the real ones have, which only sets a variable.
    place.write("lower/build.rs", "fn main() {\n    println!(\"cargo::rustc-env=SOURCE=1\");\n}\n");
    let question = "bundle fees::fee twice alone page0 page1 logs::dup";
    let mut session = place.open();
    session.ask(question);
    assert_eq!(indexed(&mut session), ["formal", "lower", "upper"]);
    for (what, edit, wanted) in EDITS {
        edit(&place);
        place.index("upper");
        let answer = session.ask(question).text;
        assert_eq!(indexed(&mut session), wanted, "{what}");
        for repo in ["lower", "upper", "formal"] {
            fs::remove_dir_all(place.0.join(repo).join("target")).unwrap();
        }
        assert_eq!(place.open().ask(question).text, answer, "{what}: other than with every index new");
    }

    git(&place.0.join("lower"), &["add", "."]);
    git(&place.0.join("lower"), &["commit", "-qm", "all"]);
    let tree = "lower/.worktrees/try";
    git(&place.0.join("lower"), &["worktree", "add", "-q", "-b", "work/try", ".worktrees/try"]);
    let mut session = place.open_in(tree);
    let answer = session.ask(question).text;
    assert_eq!(answer, place.open().ask(question).text);
    assert_eq!(indexed(&mut session), [""; 0], "a worktree takes the index of the same code");
    place.edit("lower/.worktrees/try/src/fees.rs", "n * 5", "n * 6");
    place.index(tree);
    assert_ne!(session.ask(question).text, answer);
    assert_eq!(indexed(&mut session), ["lower"]);
}

// What the indexes kept across the edits so far say, against all of them built again.
fn same_as_new(workspace: &real::Workspace) {
    let names: BTreeSet<&str> = ["lines", "needs", "deals"]
        .iter()
        .flat_map(|repo| workspace.texts.iter().filter(move |((of, _), _)| of == repo))
        .flat_map(|(_, text)| text.lines().filter_map(real::named))
        .collect();
    let answers = || {
        let mut session = workspace.open();
        let ask = |name: &&str| session.ask(&format!("impact {name}")).text;
        names.iter().map(ask).collect::<Vec<_>>()
    };
    let kept = answers();
    for repo in ["deals", "formal", "lines", "needs", "wtn", "wtn-vpn"] {
        fs::remove_file(workspace.root.join(repo).join("target/map.state")).unwrap();
        let _ = fs::remove_file(workspace.root.join(repo).join("target/map.previous.state"));
    }
    let new = answers();
    measured("index.reused.compared", names.len(), "names");
    measured("index.reused.other", kept.iter().zip(&new).filter(|(kept, new)| kept != new).count(), "answers");
    assert!(kept == new);
}

#[test]
#[ignore = "a measurement"]
fn builds_after_each_edit() {
    let Some(workspace) = real::workspace() else { return };
    let folders = fs::read_dir(&workspace.root).unwrap().map(|entry| entry.unwrap().path());
    for target in folders.map(|folder| folder.join("target")).filter(|target| target.is_dir()) {
        fs::remove_dir_all(target).unwrap();
    }
    let edit = |file: &str, change: &dyn Fn(String) -> String| {
        let path = workspace.root.join(file);
        let text = fs::read_to_string(&path).unwrap();
        let next = change(text.clone());
        assert_ne!(next, text, "{file}");
        fs::write(path, next).unwrap();
    };
    let append = |file: &str, more: &str| edit(file, &|text| format!("{text}\n{more}\n"));
    let inside = |text: String| {
        let line = text.lines().find(|line| line.trim().starts_with("pub fn ") && line.ends_with(" {")).unwrap();
        text.replacen(line, &format!("{line}\nlet _ = 0;"), 1)
    };
    let steps: [(&str, &dyn Fn()); 7] = [
        ("first", &|| {}),
        ("again", &|| {}),
        ("body-below", &|| edit("lines/src/map.rs", &inside)),
        ("test-below", &|| append("lines/src/map.rs", &format!("#[test]\nfn {ADDED}() {{}}"))),
        ("signature-below", &|| append("lines/src/map.rs", &format!("pub fn {ADDED}() {{}}"))),
        ("body-above", &|| append("wtn/src/lib.rs", &format!("fn {ADDED}() {{}}"))),
        ("tool", &|| append("formal/src/lib.rs", &format!("fn {ADDED}() {{}}"))),
    ];
    for (step, change) in steps {
        change();
        let mut session = workspace.open();
        assert!(!session.ask("show main").failed());
        let phases = session.ask("phases").answer().clone();
        let indexed = phases["indexed"].as_object().unwrap();
        measured(&format!("index.{step}.builds"), indexed.len(), "repositories");
        measured(&format!("index.{step}.read"), &phases["bytes"], "bytes");
        measured(&format!("index.{step}.ready"), phases["index"].as_u64().unwrap() / 1000, "ms");
        if step == "first" {
            indexed.iter().for_each(|(repo, time)| {
                measured(&format!("index.cold.{repo}"), time.as_u64().unwrap() / 1000, "ms");
            });
        }
        println!("answered index.{step} = {}", indexed.keys().cloned().collect::<Vec<_>>().join(" "));
        if step == "test-below" {
            same_as_new(&workspace);
        }
    }
}
