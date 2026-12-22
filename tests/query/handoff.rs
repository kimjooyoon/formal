use super::*;

const NAMES: &str = "fee page1";

type Change = (&'static str, fn(&Place), &'static [&'static str]);

// One at a time, each on top of the last. No file and no function gets another name.
const CHANGES: [Change; 8] = [
    ("implementation", |place| place.edit("upper/src/page1.rs", "words", "others"), &["upper patch"]),
    ("untracked file", |place| place.write("upper/src/new.rs", "fn new() {}\n"), &["upper patch"]),
    ("the same file again", |place| place.write("upper/src/new.rs", "fn new() { }\n"), &["upper patch"]),
    ("patch of the sibling", |place| place.edit("lower/src/fees.rs", "n * 5", "n * 6"), &["lower patch"]),
    ("Cargo.lock", |place| place.edit("upper/Cargo.lock", "#1", "#2"), &["upper Cargo.lock"]),
    ("commit of the sibling", |place| commit(place, "lower", "-am"), &["lower HEAD", "lower patch"]),
    ("only the HEAD of the sibling", |place| commit(place, "lower", "--allow-empty -m"), &["lower HEAD"]),
    ("an unrelated file", |place| place.write("lower/notes.txt", "notes"), &["lower patch"]),
];

fn commit(place: &Place, repo: &str, how: &str) {
    let args = [&["commit", "-q"][..], &how.split(' ').collect::<Vec<_>>(), &["next"]].concat();
    git(&place.0.join(repo), &args);
}

fn commands(plan: &Value) -> Vec<String> {
    ["checks", "measurements"].iter().filter_map(|of| plan[of].as_array()).flatten().map(Value::to_string).collect()
}

fn basis(reply: &Reply) -> String {
    let basis = reply.answer()["basis"].as_str().unwrap();
    assert!(!basis.contains(' '));
    basis.into()
}

#[test]
fn a_plan_is_reused_only_while_all_that_it_was_made_from_stands() {
    let place = Place::new("handoff", 3);
    let (mut all, mut some) = {
        let mut first = place.open();
        (basis(&first.ask("handoff")), basis(&first.ask(&format!("handoff {NAMES}"))))
    };
    for (what, change, wanted) in CHANGES {
        change(&place);
        for (basis_now, checks) in [(&mut all, "checks".to_string()), (&mut some, format!("checks {NAMES}"))] {
            // Another agent has another session.
            let mut next = place.open();
            let reply = next.ask(&format!("reuse {basis_now}"));
            let changed: Vec<&str> =
                reply.answer()["changed"].as_array().unwrap().iter().map(|one| one.as_str().unwrap()).collect();
            assert_eq!(changed, wanted, "{what}");
            let fresh = place.open().ask(&checks);
            assert_eq!(&reply.answer()["plan"], fresh.answer(), "{what}, {checks}");
            *basis_now = basis(&reply);
            assert_eq!(next.ask(&format!("reuse {basis_now}")).text, "{\"answer\":{\"current\":true,\"ran\":false}}\n");
        }
    }
}

#[test]
fn a_plan_without_a_basis_is_made_again() {
    let place = Place::new("handoff-none", 2);
    place.edit("lower/src/fees.rs", "n * 5", "n * 6");
    let checks = place.open().ask("checks").value["answer"].clone();
    let cut = basis(&place.open().ask("handoff")).replace(':', "");
    for question in ["reuse".to_string(), "reuse checks".into(), "reuse ;".into(), format!("reuse {cut}")] {
        let reply = place.open().ask(&question);
        assert_eq!(reply.answer()["changed"][0], "no basis", "{question}");
        assert_eq!(reply.answer()["plan"], checks, "{question}");
    }
}

// The only thing that says a check passed is a count of tests in what ran.
fn is_pass(value: &Value) -> bool {
    let checks = value["checks"].as_array();
    checks.is_some_and(|all| !all.is_empty() && all.iter().all(|one| one["passed"].as_u64().is_some_and(|n| n > 0)))
}

#[test]
fn a_reused_plan_is_no_pass() {
    let place = Place::new("handoff-pass", 2);
    place.edit("lower/src/fees.rs", "n * 5", "n * 6");
    let mut session = place.open();
    let handoff = session.ask("handoff");
    let reuse = session.ask(&format!("reuse {}", basis(&handoff)));
    for reply in [&handoff, &reuse] {
        assert_eq!(reply.answer()["ran"], false);
        assert!(!is_pass(reply.answer()) && !is_pass(&reply.answer()["plan"]), "{}", reply.text);
        assert!(!reply.text.contains("passed"));
    }
    assert!(is_pass(&serde_json::json!({"checks":[{"passed":1}]})));
}

#[test]
#[ignore = "a measurement"]
fn costs_of_handing_a_plan_on() {
    let place = Place::new("handoff-costs", 200);
    let mut last = basis(&place.open().ask("handoff"));
    let (mut missing, mut asked_again, mut same) = (0, 0, 0);
    for (what, change, _) in CHANGES {
        if what == "the same file again" {
            continue;
        }
        change(&place);
        let reply = place.open().ask(&format!("reuse {last}"));
        let checks = place.open().ask("checks");
        let (plan, fresh) = (commands(&reply.answer()["plan"]), commands(checks.answer()));
        missing += fresh.iter().filter(|command| !plan.contains(command)).count();
        if what == "an unrelated file" {
            asked_again += usize::from(reply.answer().get("changed").is_some());
        }
        last = basis(&reply);
        same += usize::from(place.open().ask(&format!("reuse {last}")).answer()["current"] == true);
    }
    measured("handoff.missing", missing, "commands");
    measured("handoff.unrelated.asked_again", asked_again, "plans");
    measured("handoff.current", same, "plans");
    for (name, question) in
        [("checks", "checks".to_string()), ("handoff", "handoff".into()), ("reuse", format!("reuse {last}"))]
    {
        let mut session = place.open();
        session.ask("checks");
        let replies: Vec<Reply> = (0..20).map(|_| session.ask(&question)).collect();
        measured(&format!("handoff.{name}.bytes"), replies[0].text.len(), "bytes");
        measured(&format!("handoff.{name}.time"), replies.iter().map(|reply| reply.micros).min().unwrap(), "us");
        measured(&format!("handoff.{name}.memory"), place.open().memory(&[question]), "KiB");
    }

    // The checks run either way. Only the question before them differs.
    let place = scope::compiled("handoff-verify", &["page"]);
    let plan = place.open().ask("handoff");
    let last = basis(&plan);
    for (name, question) in [("checks", "checks".to_string()), ("reuse", format!("reuse {last}"))] {
        let round = |_| {
            let start = Instant::now();
            assert!(!place.open_as_is().ask(&question).failed());
            for check in plan.answer()["plan"]["checks"].as_array().unwrap() {
                let argv: Vec<&str> =
                    check["argv"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap()).collect();
                let folder = place.0.join(check["repo"].as_str().unwrap());
                let done = Command::new(argv[0]).args(&argv[1..]).current_dir(folder).output().unwrap();
                assert!(done.status.success());
            }
            start.elapsed().as_millis()
        };
        round(0);
        measured(&format!("handoff.{name}.verified"), (0..5).map(round).min().unwrap(), "ms");
    }
}
