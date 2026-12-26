use super::*;

const SAMPLE: &str = r#"{"repo":"m","roots":["a"],"nodes":[{"id":"a","out":["job"],"src":["src.rs#fn open("]},{"id":"b","in":["a"],"out":["quote"],"src":["src.rs"]},{"id":"c","in":["a","b"],"out":["ticket"],"src":["src.rs"]},{"id":"d","out":["other"],"src":["src.rs"]}]}"#;

#[test]
fn linked_graphs_share_nodes_stop_at_cycles_and_pin_each_first_read() {
    let root = crate::tests::folder("linked-graph");
    let other = root.join("other");
    fs::create_dir_all(other.join("spec")).unwrap();
    let link = |target: &str| SAMPLE.replace("\"id\":\"a\"", &format!("\"id\":\"a\",\"uses\":[\"{target}\"]"));
    fs::write(other.join(FILE), link("m/c").replace("\"repo\":\"m\"", "\"repo\":\"other\"")).unwrap();
    let mut session = Session::new(Graph::read(&link("other/b")).unwrap(), vec![other]);
    let mut buf = Vec::new();
    session.stream(&b"c\n--linked c m/b c\nother/missing c\n\n../unknown\na\n"[..], &mut buf).unwrap();
    let rows = String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0]["answer"]["m"], rows[1]["answer"]["m"]);
    assert!(rows[0]["answer"].get("other").is_none());
    assert_eq!(rows[1]["answer"]["other"].as_array().unwrap().len(), 2);
    for row in &rows[2..5] {
        assert!(row["error"].is_string() && row.get("answer").is_none());
    }
    assert_eq!(rows[5]["answer"]["m"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
    assert_eq!(session.answer("--linked c").unwrap(), session.answer("m/c other/b").unwrap());
    for bad in ["a", "../x", "a/", "a/b/c", "/b"] {
        assert!(Graph::read(&link(bad)).is_err());
    }
}

#[test]
fn graph_session_rejects_mislabeled_checkout_without_caching_it() {
    let root = crate::tests::folder("graph-label");
    let other = root.join("other");
    fs::create_dir_all(other.join("spec")).unwrap();
    let mut s = Session::new(Graph::read(SAMPLE).unwrap(), vec![other.clone()]);
    fs::write(other.join(FILE), SAMPLE).unwrap();
    assert!(s.answer("b other/a").is_err());
    fs::write(other.join(FILE), SAMPLE.replace("\"repo\":\"m\"", "\"repo\":\"other\"")).unwrap();
    assert!(s.answer("b other/a").is_ok());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn edit_checks_version_dependencies_anchors_and_whole_patch_before_replacing() {
    let root = crate::tests::folder("graph-edit");
    for name in ["spec", "target"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    let file = root.join(FILE);
    fs::write(&file, SAMPLE).unwrap();
    fs::write(root.join("src.rs"), "fn open() {}").unwrap();
    let base = crate::digest(SAMPLE);
    let patch = |v| edit(&root, serde_json::from_value(v).unwrap());
    for bad in [
        json!({"base":base,"remove":["a"]}),
        json!({"base":base,"remove":["d","missing"]}),
        json!({"base":base,"roots":["bad"]}),
        json!({"base":base,"put":[{"id":"d","out":["x"],"src":["src.rs#absent"]}]}),
        json!({"base":base,"remove":["b"],"put":[{"id":"b","out":["x"],"src":["src.rs"]}]}),
    ] {
        assert!(patch(bad).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), SAMPLE);
    }
    let good =
        json!({"base":base,"remove":["d"],"put":[{"id":"e","in":["b"],"src":["src.rs"],"out":["ok"]}],"roots":["e"]});
    patch(good.clone()).unwrap();
    assert!(patch(good).is_err());
    let g = Graph::read(&fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(g.select(&["e"]).unwrap().len(), 3);
    assert_eq!(g.roots, ["e"]);
    assert!(g.select(&["d"]).is_err());
    let links = affected(&BTreeMap::from([("m".into(), root.clone())]), &BTreeSet::from(["m/src.rs".into()]));
    assert_eq!(links, ["m/a", "m/b", "m/c", "m/e"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn navigation_exposes_every_registered_tool_and_both_directions() {
    let g = Graph::read(SAMPLE).unwrap();
    let nav = |id: &str| navigate(&g, Some(id)).unwrap();
    let tools = nav("@tools");
    for (group, name) in crate::names() {
        let target = format!("@:{name}");
        assert!(tools["_links"][group].as_array().unwrap().contains(&link(&target)));
        let calls = nav(&target)["calls"].as_array().unwrap().clone();
        assert!(calls.iter().all(|call| crate::first(call[0].as_str().unwrap()) == name), "{calls:?}");
    }
    assert_eq!(tools["_links"]["keep"].as_array().unwrap().iter().filter(|one| **one == link("@:worktree")).count(), 1);
    assert!(navigate(&g, Some("@:nothing")).is_err());
    assert_eq!(nav("b")["_links"]["requires"][0], link("a"));
    assert_eq!(nav("b")["_links"]["enables"][0], link("c"));
    assert!(navigate(&g, Some("absent")).is_err());
}

#[test]
fn graph_slices_share_prerequisites_and_reject_partial_requests() {
    let g = Graph::read(SAMPLE).unwrap();
    let names = g.select(&["c", "a", "c"]).unwrap().iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["a", "b", "c"]);
    assert!(g.select(&["a", "unknown"]).is_err());
    for bad in [
        SAMPLE.replace("\"id\":\"d\"", "\"id\":\"b\""),
        SAMPLE.replace("[\"a\",\"b\"]", "[\"a\",\"c\"]"),
        SAMPLE.replace("[\"a\",\"b\"]", "[\"b\",\"b\"]"),
        SAMPLE.replace("\"roots\":[\"a\"]", "\"roots\":[\"x\"]"),
    ] {
        assert!(Graph::read(&bad).is_err());
    }
}

#[test]
fn graph_rejects_missing_evidence_and_outside_paths() {
    let root = crate::tests::folder("graph-evidence");
    let g = Graph::read(SAMPLE).unwrap();
    assert!(g.evidence(&root).is_err());
    fs::write(root.join("src.rs"), "fn open() {}").unwrap();
    g.evidence(&root).unwrap();
    for bad in [SAMPLE.replace("fn open", "fn closed"), SAMPLE.replace("src.rs", "../src.rs")] {
        assert!(Graph::read(&bad).unwrap().evidence(&root).is_err());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bootstrap_uses_the_source_without_requiring_an_execution() {
    let g = Graph::read(SAMPLE).unwrap();
    let v = boot::entry(&g, Path::new(".")).unwrap();
    assert_eq!(v, json!({"_links":{"entry":{"href":"formal:graph","argv":["cargo","formal"]},"source":{"href":FILE}}}));
    assert_eq!(v, boot::entry(&g, Path::new(".")).unwrap());
}

#[test]
fn bootstrap_pins_only_one_declared_local_read() {
    let root = crate::tests::folder("local-read");
    fs::create_dir_all(root.join("data")).unwrap();
    let path = root.join("data/vector.json");
    let src = json!({"v":"example.1","schema":{},"cases":[3,7],"run":false});
    let bytes = serde_json::to_vec(&src).unwrap();
    fs::write(&path, &bytes).unwrap();
    let pin = crate::setup::sum(&path).unwrap();
    let guard =
        json!(["operator_only", "sha256_required", "unknown_hold", "no_execution", "no_submission", "no_authority"]);
    let ex = json!({"file":"data/vector.json","v":"example.1","sha256":pin,"bytes":bytes.len(),
        "schema":"/schema","pointer":"/cases/{i}","i":[0,1],"otherwise":"hold"});
    let mut doc: Value = serde_json::from_str(SAMPLE).unwrap();
    let configure = |n: &mut Value| {
        n["op"] = json!("read_one");
        n["out"] = json!(["example.1"]);
        n["guard"] = guard.clone();
        n["example"] = ex.clone();
    };
    configure(&mut doc["nodes"][0]);
    let boot = |doc: &Value| boot::entry(&Graph::read(&doc.to_string()).unwrap(), &root);
    assert_eq!(
        boot(&doc).unwrap()["_links"]["read_one"],
        json!({"node":"a","v":"example.1","guard":guard,
        "href":"data/vector.json","sha256":pin,"bytes":bytes.len()})
    );
    let mut more = doc.clone();
    configure(&mut more["nodes"][1]);
    assert!(boot(&more).unwrap()["_links"].get("read_one").is_none());
    for (key, bad) in [
        ("file", json!("../vector.json")),
        ("file", json!("https://remote/x.json")),
        ("file", json!("data/link.json")),
        ("bytes", json!(bytes.len() + 1)),
        ("sha256", json!("0".repeat(64))),
        ("sha256", Value::Null),
        ("v", Value::Null),
        ("v", json!("other")),
        ("schema", json!("/missing")),
        ("otherwise", json!("run")),
        ("pointer", json!("/cases/0")),
        ("i", json!([1, 0])),
        ("i", json!([0, 2])),
    ] {
        let mut altered = doc.clone();
        altered["nodes"][0]["example"][key] = bad;
        assert!(boot(&altered).is_err(), "{key}");
    }
    let mut wrong = doc.clone();
    wrong["nodes"][0]["guard"][0] = json!("run");
    assert!(boot(&wrong).is_err());
    let mut swapped = src.clone();
    swapped["cases"][0] = json!(8);
    fs::write(&path, swapped.to_string()).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), bytes.len() as u64);
    assert!(boot(&doc).is_err());
    for (k, v) in
        [("v", json!("example.2")), ("send", json!(true)), ("authority", json!("all")), ("audience", json!("client"))]
    {
        let mut payload = src.clone();
        payload[k] = v;
        let bytes = serde_json::to_vec(&payload).unwrap();
        fs::write(&path, &bytes).unwrap();
        let mut altered = doc.clone();
        altered["nodes"][0]["example"]["bytes"] = json!(bytes.len());
        altered["nodes"][0]["example"]["sha256"] = json!(crate::setup::sum(&path).unwrap());
        assert!(boot(&altered).is_err());
    }
    fs::write(&path, bytes).unwrap();
    std::os::unix::fs::symlink(&path, root.join("data/link.json")).unwrap();
    doc["nodes"][0]["example"]["file"] = json!("data/link.json");
    assert!(boot(&doc).is_err());
    fs::remove_dir_all(root).unwrap();
}
