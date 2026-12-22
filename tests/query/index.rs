use super::*;

const ADDED: &str = "added_for_the_measurement";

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
    }
}
