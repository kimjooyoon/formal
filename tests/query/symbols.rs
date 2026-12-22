use super::*;

fn id_of(session: &mut Session, name: &str) -> String {
    let answer = session.ask(&format!("show-each {name}"));
    let all = answer.answer()["definitions"].as_array().unwrap();
    assert_eq!(all.len(), 1, "{}", answer.text);
    all[0]["id"].as_str().unwrap().into()
}

#[test]
fn an_id_from_find_opens_only_what_it_named() {
    let place = Place::new("ids", 2);
    let mut session = place.open();
    let found = session.ask("find-ids what is kept fee");
    let line = found.answer().as_str().unwrap().lines().next().unwrap().to_string();
    let plain = session.ask("find what is kept fee").answer().as_str().unwrap().lines().next().unwrap().to_string();
    let (id, rest) = line.split_once(' ').unwrap();
    assert_eq!(format!("{} {rest}", id.split_once('~').unwrap().0), plain);
    assert!(id.starts_with("lower/src/fees.rs:1~"), "{id}");
    for call in ["show", "impact", "tests", "checks", "checks-each", "checks-map"] {
        let [by_id, by_name] = [id, "fee"].map(|name| session.ask(&format!("{call} {name}")).answer().clone());
        assert_eq!(by_id, by_name, "{call}");
    }
    let alone = id_of(&mut session, "alone");
    let twice = id_of(&mut session, "twice");
    let generic = id_of(&mut session, "Log<T>::entry");
    assert_ne!(generic, id_of(&mut session, "Plain::entry"));
    let show = |session: &mut Session, id: &str| session.ask(&format!("show {id}"));

    place.edit("lower/src/fees.rs", "/// What", "// A line above.\n\n/// What");
    assert!(show(&mut session, id).error().starts_with("stale: "), "an open session is of before the edit");
    let mut session = place.open();
    assert!(show(&mut session, id).answer().as_str().unwrap().starts_with("lower/src/fees.rs:3\n/// What is kept."));

    place.edit("lower/src/fees.rs", "n * 5", "n * 6");
    place.edit("lower/src/fees.rs", "pub fn alone() {}\n", "");
    let text = fs::read_to_string(place.0.join("lower/src/fees.rs")).unwrap();
    let moved = "pub fn twice(n: u64) -> u64 {\n    fee(n) * 2\n}\n";
    place.write("lower/src/fees.rs", &text.replace(moved, ""));
    place.write("lower/src/moved.rs", moved);
    let mut session = place.open();
    let changed = show(&mut session, id).error().to_string();
    assert!(changed.starts_with(&format!("changed {id}: lower/src/fees.rs:3~")), "{changed}");
    let next = changed.rsplit(' ').next().unwrap();
    assert!(show(&mut session, next).answer().as_str().unwrap().contains("n * 6"));
    let moved = show(&mut session, &twice).error().to_string();
    assert!(moved.starts_with(&format!("moved {twice}: lower/src/moved.rs:1~")), "{moved}");
    assert!(show(&mut session, &alone).error().starts_with(&format!("deleted {alone}")));
    assert!(!show(&mut session, &generic).failed());
    for wrong in ["lower/src/fees.rs:3~", "~", "lower~0123456789ab", "lower/src/fees.rs:3~가나다라"] {
        assert!(show(&mut session, wrong).failed(), "{wrong}");
    }
}

#[test]
fn twins_in_one_file_are_told_apart_by_line_or_not_at_all() {
    let place = Place::new("twins", 1);
    let twin = "#[cfg(unix)]\npub fn twin() {}\n\n";
    place.write("lower/src/fees.rs", &twin.repeat(2));
    let mut session = place.open();
    let both = session.ask("show-each twin").answer().clone();
    let ids: Vec<&str> =
        both["definitions"].as_array().unwrap().iter().map(|one| one["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert!(
            session.ask(&format!("show {id}")).answer().as_str().unwrap().starts_with(id.split_once('~').unwrap().0)
        );
    }
    place.edit("lower/src/fees.rs", "#[cfg", "// Above.\n\n#[cfg");
    let mut session = place.open();
    assert!(session.ask(&format!("show {}", ids[0])).error().starts_with(&format!("ambiguous {}: ", ids[0])));
    for (count, more) in [(8, false), (11, true)] {
        place.write("lower/src/fees.rs", &twin.repeat(count));
        let error = place.open().ask("bundle twin").error().to_string();
        assert_eq!((error.matches('~').count(), error.ends_with(" and 3 more")), (8, more), "{error}");
        assert_eq!(error.contains(" more"), more);
    }
}

#[test]
fn repeated_names_send_each_body_once_and_rebuild_show() {
    let place = Place::new("each", 4);
    let mut session = place.open();
    for names in
        ["fee", "dup", "page1 fee page1 dup Log::entry logs::dup fee", "Plain::entry entry", "page3 page2 page1 page0"]
    {
        let each = session.ask(&format!("show-each {names}"));
        assert_eq!(shown(each.answer()), session.ask(&format!("show {names}")).answer().as_str().unwrap(), "{names}");
        assert_eq!(each.answer()["refs"].as_array().unwrap().len(), names.split(' ').count());
        let mut ids: Vec<_> =
            each.answer()["definitions"].as_array().unwrap().iter().map(|one| one["id"].to_string()).collect();
        let all = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all, "each body once");
    }
    assert_eq!(session.ask("show-each fee gone").error(), session.ask("show fee gone").error());
}

#[test]
fn one_bundle_says_what_find_show_impact_and_tests_say() {
    let place = Place::new("bundle", 6);
    let mut session = place.open();
    for names in ["fee", "page1", "fee page1 fee", "twice page5_is_right", "page5_is_right fee page5_is_right", "alone"]
    {
        let bundle = session.ask(&format!("bundle {names}")).answer().clone();
        assert_eq!(shown(&bundle), session.ask(&format!("show {names}")).answer().as_str().unwrap());
        let tests = session.ask(&format!("tests {names}")).answer().clone();
        let text = |of: &Value| of.as_str().unwrap().to_string();
        let mut linked: Vec<Row> = tests["linked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|one| {
                let file = format!("{}/{}", text(&one["repo"]), text(&one["file"]));
                (file, text(&one["name"]), one["line"].as_u64().unwrap(), one["distance"].as_u64().unwrap())
            })
            .collect();
        linked.sort();
        assert_eq!(rows(&bundle["tests"]), linked, "{names}");
        let checks = session.ask(&format!("checks {names}")).answer().clone();
        for part in ["checks", "measurements", "integration_files"] {
            assert_eq!(bundle[part], checks[part], "{names}: {part}");
        }
    }
    let users = rows(&session.ask("bundle fee").answer()["users"]);
    assert_eq!((users.len(), &*users[0].1, users[0].3), (7, "fees::twice", 1));
    assert!(session.ask("impact fee").answer().as_str().unwrap().contains("code that it reaches: lower 1, upper 6;"));
    assert_eq!(session.ask("bundle alone").answer()["checks"].as_array().unwrap().len(), 1, "a plan without links");
}

#[test]
fn a_bundle_keeps_its_limits_and_names_every_wrong_name_at_once() {
    let place = Place::new("limits", 3);
    let mut session = place.open();
    let wrong = session.ask("bundle fee dup nothing_there fees::gone").error().to_string();
    let lines: Vec<&str> = wrong.lines().collect();
    assert_eq!(lines.len(), 3, "{wrong}");
    assert!(lines[0].starts_with("ambiguous dup: lower/src/fees.rs:12~") && lines[0].contains(" lower/src/logs.rs:"));
    assert_eq!(lines[1], "no nothing_there");
    assert!(lines[2].starts_with("no fees::gone; near: lower/src/fees.rs:"));
    let id = lines[0].rsplit(' ').next().unwrap();
    assert!(shown(session.ask(&format!("bundle {id}")).answer()).contains("n + 1"));

    let whole = session.ask("bundle fee page1");
    let count = ["users", "tests"].map(|of| rows(&whole.answer()[of]).len()).iter().sum::<usize>() + 2;
    let (bytes, exact) = (whole.text.len(), |rows, bytes| format!("bundle rows={rows} bytes={bytes} fee page1"));
    assert_eq!(session.ask(&exact(count, bytes)).text, whole.text);
    for (question, missing) in [(exact(count - 1, bytes), "fee page1"), (exact(count, bytes - 1), "page1")] {
        let error = session.ask(&question).error().to_string();
        let alone = ["fee", "page1"].map(|name| session.ask(&format!("bundle {name}")).text.len());
        let needs = format!("needs rows={count} bytes={bytes}, one by one rows=8 bytes={}; ", alone[0].max(alone[1]));
        assert!(error.starts_with(&format!("too small: {needs}")), "{error}");
        assert!(error.ends_with(&format!("; missing: {missing}")), "{error}");
    }
    for bad in ["bundle", "bundle rows=9", "bundle rows=x fee", "bundle bytes=-1 fee"] {
        assert!(session.ask(bad).failed(), "{bad}");
    }
    place.edit("upper/src/page2.rs", "words", "other words");
    assert!(session.ask("bundle fee").error().contains("page2.rs changed; restart the query"));
    assert!(!session.ask("impact fee").failed(), "the older questions are of the snapshot");
    let mut session = place.open();
    assert!(!session.ask("bundle fee").failed());
    place.write("upper/tests/more.rs", "#[test]\nfn more() {\n    fee(1);\n}\n");
    assert!(session.ask("bundle fee").error().starts_with("stale: "), "a new file is a change");
}
