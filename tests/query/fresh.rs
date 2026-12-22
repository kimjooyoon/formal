use super::*;

const KINDS: [&str; 14] = [
    "find page alone",
    "find-ids page alone",
    "show fee alone",
    "ids page0 alone",
    "handoff",
    "handoff fee page0",
    "show-each fee alone fee",
    "impact alone",
    "tests alone",
    "bundle alone page0",
    "checks alone",
    "checks",
    "checks-each alone fee",
    "checks-map alone fee",
];

type Edit = (&'static str, fn(&Place));

const EDITS: [Edit; 5] = [
    ("a new caller", |place| place.edit("upper/src/page0.rs", "    lower::", "    lower::fees::alone();\n    lower::")),
    ("another body", |place| place.edit("lower/src/fees.rs", "alone() {}", "alone() { fee(9); }")),
    ("a new file", |place| place.write("upper/tests/more.rs", "#[test]\nfn more() {\n    alone();\n}\n")),
    ("a file is gone", |place| fs::remove_file(place.0.join("upper/tests/more.rs")).unwrap()),
    ("nothing but the times", |place| place.edit("lower/src/logs.rs", "dup(1)", "dup(1)")),
];

#[test]
fn no_kind_of_question_is_answered_from_before_an_edit() {
    let place = Place::new("fresh", 2);
    // Each kind has a session of its own: nothing else has read the files again for it.
    let mut sessions = KINDS.map(|_| place.open());
    let mut before: Vec<String> = sessions.iter_mut().zip(KINDS).map(|(one, kind)| one.ask(kind).text).collect();
    let mut others = [0; KINDS.len()];
    for (what, edit) in EDITS {
        edit(&place);
        let mut fresh = place.open();
        for (at, kind) in KINDS.iter().enumerate() {
            let now = sessions[at].ask(kind);
            assert!(!now.failed(), "{kind}, {what}: {}", now.text);
            assert_eq!(now.text, fresh.ask(kind).text, "{kind}, {what}");
            others[at] += usize::from(now.text != before[at]);
            before[at] = now.text;
        }
    }
    assert!(others.iter().all(|count| *count > 0), "an edit that a kind didn't see: {others:?}");
}

#[test]
fn what_cant_be_read_again_is_refused_in_one_line() {
    let place = Place::new("fresh-refused", 1);
    let mut session = place.open();
    let before = session.ask("show fee").text;
    place.edit("lower/src/fees.rs", "n * 5", "n * 8");
    place.write("rust-analyzer", "#!/bin/sh\nexit 1\n");
    for kind in KINDS {
        let answer = session.ask(kind);
        assert_eq!(answer.error().lines().count(), 1, "{kind}: {}", answer.text);
    }
    place.edit("lower/src/fees.rs", "n * 8", "n * 5");
    assert_eq!(session.ask("show fee").text, before, "the older index fits again");
}
