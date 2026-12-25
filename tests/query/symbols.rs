use super::*;

fn id_of(session: &mut Session, name: &str) -> String {
    let ids = session.ask(&format!("ids {name}")).answer().clone();
    assert_eq!(ids.as_array().unwrap().len(), 1, "{ids}");
    ids[0].as_str().unwrap().into()
}

#[test]
fn an_id_from_find_opens_only_what_it_named() {
    let place = Place::new("ids", 2);
    let mut session = place.open();
    let found = session.ask("find-ids what is kept fee").answer()[0].clone();
    let plain = session.ask("find what is kept fee").answer()[0].clone();
    let id = found[0].as_str().unwrap();
    assert_eq!(json!([id.split_once('~').unwrap().0, found[1], found[2]]), plain);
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
    place.index("upper");
    let shown = show(&mut session, id).answer()[0].clone();
    assert!(shown[0] == "lower/src/fees.rs:3" && shown[1].as_str().unwrap().starts_with("/// What is kept."));

    place.edit("lower/src/fees.rs", "n * 5", "n * 6");
    place.edit("lower/src/fees.rs", "pub fn alone() {}\n", "");
    let text = fs::read_to_string(place.0.join("lower/src/fees.rs")).unwrap();
    let moved = "pub fn twice(n: u64) -> u64 {\n    fee(n) * 2\n}\n";
    place.write("lower/src/fees.rs", &text.replace(moved, ""));
    place.write("lower/src/moved.rs", moved);
    let mut session = place.open();
    // The code, the ID that it is about, and the first of those that are there now.
    let mut refused = |id: &str| {
        let reply = show(&mut session, id);
        let (code, fault) = reply.fault();
        assert_eq!(fault["id"], id);
        (code.to_string(), fault["ids"][0].as_str().unwrap_or_default().to_string())
    };
    let (changed, next) = refused(id);
    assert!(changed == "changed" && next.starts_with("lower/src/fees.rs:3~"), "{changed} {next}");
    let (moved, to) = refused(&twice);
    assert!(moved == "moved" && to.starts_with("lower/src/moved.rs:1~"), "{moved} {to}");
    assert_eq!(refused(&alone), ("deleted".into(), String::new()));
    assert!(show(&mut session, &next).said().contains("n * 6"));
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
    let both = session.ask("ids twin").answer().clone();
    let ids: Vec<&str> = both.as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert_eq!(session.ask(&format!("show {id}")).answer()[0][0], id.split_once('~').unwrap().0);
    }
    place.edit("lower/src/fees.rs", "#[cfg", "// Above.\n\n#[cfg");
    let mut session = place.open();
    let refused = session.ask(&format!("show {}", ids[0]));
    let (code, fault) = refused.fault();
    assert_eq!((code, &fault["name"]), ("ambiguous", &json!(ids[0])));
    for (count, last) in [(8, Value::Null), (11, json!({"cut":3}))] {
        place.write("lower/src/fees.rs", &twin.repeat(count));
        let refused = place.open().ask("bundle twin");
        let (code, fault) = refused.fault();
        assert_eq!((code, refused.text.matches('~').count(), &fault["ids"][8]), ("ambiguous", 8, &last));
    }
}

#[test]
fn repeated_names_send_each_body_once_and_rebuild_show() {
    let place = Place::new("each", 4);
    let mut session = place.open();
    let long = "page1 fee page1 dup page1 Log::entry logs::dup page1 fee page1";
    for (names, is_short) in [
        ("fee", false),
        ("dup", false),
        ("alone alone", false),
        ("Plain::entry entry", false),
        ("page3 page2 page1 page0", false),
        (long, true),
    ] {
        let each = session.ask(&format!("show-each {names}"));
        let show = session.ask(&format!("show {names}"));
        assert_eq!(&shown(each.answer()), show.answer(), "{names}");
        assert!(each.text.len() < show.text.len() || each.text == show.text, "never more than show: {names}");
        assert_eq!(each.answer().is_object(), is_short, "{names}");
        if is_short {
            assert_eq!(each.answer()["refs"].as_array().unwrap().len(), names.split(' ').count());
            let mut ids: Vec<_> =
                each.answer()["definitions"].as_array().unwrap().iter().map(|one| one["id"].to_string()).collect();
            assert_eq!(ids.len(), 5);
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), 5, "each body once");
        }
    }
    assert_eq!(session.ask("show-each fee gone").fault(), session.ask("show fee gone").fault());
}

#[test]
fn one_bundle_says_what_find_show_impact_and_tests_say() {
    let place = Place::new("bundle", 6);
    let mut session = place.open();
    for names in ["fee", "page1", "fee page1 fee", "twice page5_is_right", "page5_is_right fee page5_is_right", "alone"]
    {
        let bundle = session.ask(&format!("bundle {names}")).answer().clone();
        assert_eq!(&shown(&bundle), session.ask(&format!("show {names}")).answer());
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
    assert_eq!(session.ask("impact fee").answer()["code"]["repos"], json!({"lower":1,"upper":6}));
    assert_eq!(session.ask("bundle alone").answer()["checks"].as_array().unwrap().len(), 1, "a plan without links");
}

#[test]
fn a_bundle_keeps_its_limits_and_names_every_wrong_name_at_once() {
    let place = Place::new("limits", 3);
    let mut session = place.open();
    let wrong = session.ask("bundle fee dup nothing_there fees::gone");
    let (code, fault) = wrong.fault();
    let errors = fault["errors"].as_array().unwrap();
    let codes: Vec<_> = errors.iter().filter_map(|error| error["error"].as_str()).collect();
    assert_eq!((code, codes), ("several", vec!["ambiguous", "no_name", "no_name"]), "{}", wrong.text);
    let ids = |of: &Value, at: usize| of[at].as_str().unwrap().to_string();
    let names = [&errors[0]["name"], &errors[1]["names"][0], &errors[2]["names"][0]];
    assert_eq!(names, ["dup", "nothing_there", "fees::gone"]);
    assert!(ids(&errors[0]["ids"], 0).starts_with("lower/src/fees.rs:12~"));
    assert!(errors[1]["near"] == json!([]) && ids(&errors[2]["near"], 0).starts_with("lower/src/fees.rs:"));
    let id = ids(&errors[0]["ids"], 1);
    assert!(id.starts_with("lower/src/logs.rs:"), "{id}");
    assert!(shown(session.ask(&format!("bundle {id}")).answer()).to_string().contains("n + 1"));

    let whole = session.ask("bundle fee page1");
    let count = ["users", "tests"].map(|of| rows(&whole.answer()[of]).len()).iter().sum::<usize>() + 2;
    let (bytes, exact) = (whole.text.len(), |rows, bytes| format!("bundle rows={rows} bytes={bytes} fee page1"));
    assert_eq!(session.ask(&exact(count, bytes)).text, whole.text);
    for (question, missing) in [(exact(count - 1, bytes), "fee page1"), (exact(count, bytes - 1), "page1")] {
        let alone = ["fee", "page1"].map(|name| session.ask(&format!("bundle {name}")).text.len());
        let wanted = json!({
            "error": "too_small",
            "needs": {"rows":count,"bytes":bytes},
            "one_by_one": {"rows":8,"bytes":alone[0].max(alone[1])},
            "missing": missing.split(' ').collect::<Vec<_>>(),
        });
        assert_eq!(session.ask(&question).value, wanted);
    }
    for bad in ["bundle", "bundle rows=9", "bundle rows=x fee", "bundle bytes=-1 fee"] {
        assert!(session.ask(bad).failed(), "{bad}");
    }
}
