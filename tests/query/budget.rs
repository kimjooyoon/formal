use std::collections::VecDeque;

use super::*;

const CALLS: usize = 200;

struct Run {
    calls: usize,
    rereads: usize,
    most: usize,
    end: Result<String, String>,
}

fn names(files: usize) -> Vec<String> {
    (0..files).map(|i| format!("page{i}")).collect()
}

// Keeps at most `budget` bytes of answers; the oldest leave first and are read again when they are needed.
fn one_by_one(session: &mut Session, names: &[String], budget: usize) -> Run {
    let wanted: Vec<String> =
        names.iter().map(|name| format!("show {name}")).chain([format!("checks {}", names.join(" "))]).collect();
    let (mut kept, mut seen) = (VecDeque::<(String, String)>::new(), Vec::new());
    let mut run = Run { calls: 0, rereads: 0, most: 0, end: Err("goes on".into()) };
    while run.calls < CALLS {
        let Some(next) = wanted.iter().find(|one| !kept.iter().any(|(kept, _)| kept == *one)) else {
            let of = |one: &String| kept.iter().find(|(kept, _)| kept == one).unwrap().1.clone();
            run.end = Ok(wanted.iter().map(of).collect());
            break;
        };
        let text = session.ask(next).text;
        run.calls += 1;
        run.rereads += usize::from(seen.contains(next));
        run.most = run.most.max(text.len());
        seen.push(next.clone());
        kept.push_back((next.clone(), text));
        while kept.iter().map(|(_, text)| text.len()).sum::<usize>() > budget {
            kept.pop_front();
        }
    }
    run
}

// Asks for all at once; an answer that can't fit ends the work with what is missing and what is needed.
fn at_once(session: &mut Session, names: &[String], budget: usize) -> Run {
    let reply = session.ask(&format!("bundle bytes={budget} {}", names.join(" ")));
    let end = if reply.failed() { Err(reply.error().to_string()) } else { Ok(reply.text.clone()) };
    Run { calls: 1, rereads: 0, most: reply.text.len(), end }
}

fn needed(error: &str) -> usize {
    error.split_once(" bytes=").unwrap().1.split(',').next().unwrap().parse().unwrap()
}

#[test]
fn a_small_budget_ends_with_what_is_missing_instead_of_rereading() {
    let place = Place::new("budget", 16);
    let mut session = place.open();
    for files in [1, 4, 16] {
        let names = names(files);
        for budget in [256, 1024, 4096, 1 << 20] {
            let (old, new) = (one_by_one(&mut session, &names, budget), at_once(&mut session, &names, budget));
            match new.end {
                Ok(answer) => {
                    let answer: Value = serde_json::from_str(&answer).unwrap();
                    assert!(new.most <= budget);
                    let show = session.ask(&format!("show {}", names.join(" ")));
                    assert_eq!(shown(&answer["answer"]), show.answer().as_str().unwrap());
                    let checks = session.ask(&format!("checks {}", names.join(" ")));
                    assert_eq!(answer["answer"]["checks"], checks.answer()["checks"], "the same conclusion");
                }
                Err(error) => {
                    assert_eq!(at_once(&mut session, &names, budget).end.unwrap_err(), error, "asked again: the same");
                    assert!(error.starts_with("too small: needs rows="), "{error}");
                    let missing: Vec<&str> = error.rsplit_once("missing: ").unwrap().1.split(' ').collect();
                    assert!(names.ends_with(&missing.iter().map(|name| name.to_string()).collect::<Vec<_>>()));
                    let fitting = &names[..files - missing.len()];
                    assert!(fitting.is_empty() || at_once(&mut session, fitting, budget).end.is_ok());
                    let needs = needed(&error);
                    assert!(at_once(&mut session, &names, needs - 1).end.is_err());
                    assert_eq!(at_once(&mut session, &names, needs).most, needs, "exactly what it needs");
                }
            }
            if budget == 1 << 20 {
                assert!(old.end.is_ok() && old.rereads == 0, "enough for both");
            }
        }
    }
    let loops = one_by_one(&mut session, &names(16), 1024);
    assert!(loops.end.is_err() && loops.calls == CALLS, "the loop that this is about");
}

#[test]
fn what_an_older_revision_answered_is_not_used_again() {
    let place = Place::new("budget-revision", 2);
    let mut session = place.open();
    let before = session.ask("bundle page0 page1").answer().clone();
    let ids: Vec<&str> =
        before["definitions"].as_array().unwrap().iter().map(|one| one["id"].as_str().unwrap()).collect();
    let again = format!("bundle have={} have={} page0 page1", ids[0], ids[1]);
    let known = session.ask(&again);
    assert!(known.answer()["definitions"].as_array().unwrap().iter().all(|one| one.get("text").is_none()));
    place.edit("upper/src/page0.rs", "words", "others");
    assert!(session.ask(&again).error().starts_with("stale: "));
    let mut session = place.open();
    let now = session.ask(&again).answer().clone();
    assert!(now["definitions"][0]["text"].as_str().unwrap().contains("others"), "changed, so sent again");
    assert!(now["definitions"][1].get("text").is_none());
    assert_ne!(now["definitions"][0]["id"], before["definitions"][0]["id"]);
}

#[test]
#[ignore = "a measurement"]
fn rereads_under_a_budget() {
    let place = Place::new("budget-measure", 16);
    let mut session = place.open();
    for files in [1, 4, 16] {
        for budget in [1024, 4096, 16384] {
            for (how, run) in [
                ("one-by-one", one_by_one(&mut session, &names(files), budget)),
                ("bundle", at_once(&mut session, &names(files), budget)),
            ] {
                let name = format!("budget.{files}-files.{budget}-bytes.{how}");
                measured(&format!("{name}.calls"), run.calls, "calls");
                measured(&format!("{name}.rereads"), run.rereads, "rereads");
                measured(&format!("{name}.most"), run.most, "bytes");
                println!(
                    "answered {name} ends = {}",
                    match run.end {
                        Ok(_) => "complete".to_string(),
                        Err(error) => error.split("; missing").next().unwrap().to_string(),
                    }
                );
            }
        }
    }
}
