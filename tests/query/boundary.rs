use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Task {
    Known,
    Ambiguous,
    Search,
    Stale,
    Unknown,
    Unlinked,
    Commands,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Single,
    ChecksMap,
}

const TASKS: [Task; 7] =
    [Task::Known, Task::Ambiguous, Task::Search, Task::Stale, Task::Unknown, Task::Unlinked, Task::Commands];

#[derive(Default)]
struct Log {
    events: Vec<&'static str>,
    calls: usize,
    kinds: Vec<String>,
    bytes: usize,
    times: Vec<u128>,
    plan: Value,
}

impl Log {
    fn ask(&mut self, session: &mut Session, question: &str) -> Option<Value> {
        let reply = session.ask(question);
        self.calls += 1;
        self.kinds.push(question.split(' ').next().unwrap().into());
        self.bytes += reply.text.len();
        self.times.push(reply.micros);
        self.events.push(if reply.failed() { "error" } else { "answer" });
        (!reply.failed()).then(|| reply.answer().clone())
    }
}

// Chooses nothing by itself: several definitions or an error end the work, an ID that an edit made old is asked for again once.
fn work(place: &Place, task: Task, how: How) -> Log {
    let (mut log, mut session) = (Log::default(), place.open());
    let name = match task {
        Task::Known | Task::Stale | Task::Commands => "page1",
        Task::Ambiguous | Task::Search => "dup",
        Task::Unknown => "nothing_there",
        Task::Unlinked => "alone",
    };
    for attempt in 0..2 {
        let find = if task == Task::Search { "find-ids" } else { "ids" };
        let found = log.ask(&mut session, &format!("{find} {name}"));
        log.times.pop(); // it waited for the index
        let Some(found) = found else { return log };
        // A search also finds what only speaks of the name.
        let is_named = |line: &&str| {
            let of = line.split(' ').nth(1).map(|name| name.trim_end_matches(':'));
            of.is_none_or(|of| of.rsplit("::").next() == Some(name))
        };
        let ids = found.as_str().unwrap().lines().filter(is_named);
        let ids: Vec<&str> = ids.map(|line| line.split(' ').next().unwrap()).collect();
        let [id] = ids.as_slice() else {
            log.events.push("choice needed");
            return log;
        };
        if task == Task::Stale && attempt == 0 {
            place.edit("upper/src/page1.rs", "words", "other words");
            place.index("upper");
        }
        let questions = match (how, task) {
            (How::Single, Task::Commands) => vec![format!("checks {id}")],
            (How::Single, _) => vec![format!("impact {id}"), format!("tests {id}"), format!("checks {id}")],
            (How::ChecksMap, Task::Commands) => vec![format!("checks-each {id}")],
            (How::ChecksMap, _) => vec![format!("checks-map {id}")],
        };
        let answers: Option<Vec<Value>> = questions.iter().map(|question| log.ask(&mut session, question)).collect();
        if let Some(answers) = answers {
            let last = answers.last().unwrap();
            log.plan = if how == How::Single { last["checks"].clone() } else { last["plans"][0]["checks"].clone() };
            log.events.push("run");
            return log;
        }
        log.events.push("ask again");
    }
    log
}

fn right(task: Task, log: &Log) -> bool {
    let runs = log.events.iter().filter(|event| **event == "run").count();
    let is_plan = log.plan.as_array().is_some_and(|plan| !plan.is_empty());
    match task {
        Task::Known | Task::Unlinked => runs == 1 && is_plan && !log.events.contains(&"error"),
        Task::Commands => runs == 1 && is_plan && !log.kinds.iter().any(|kind| kind == "checks-map"),
        Task::Stale => runs == 1 && is_plan && log.events.contains(&"ask again"),
        Task::Ambiguous | Task::Search => runs == 0 && log.events.last() == Some(&"choice needed"),
        Task::Unknown => runs == 0 && log.events == ["error"],
    }
}

fn goes_on_after_an_error(log: &Log) -> bool {
    log.events.windows(2).any(|two| two[0] == "error" && two[1] != "ask again")
}

#[test]
fn nothing_runs_after_an_error_or_an_open_choice() {
    for task in TASKS {
        for how in [How::Single, How::ChecksMap] {
            let log = work(&Place::new(&format!("boundary-{task:?}-{how:?}"), 3), task, how);
            assert!(right(task, &log) && !goes_on_after_an_error(&log), "{task:?} {how:?}: {:?}", log.events);
        }
    }
    let place = Place::new("boundary-plans", 3);
    let mut session = place.open();
    let ambiguous = session.ask("bundle dup").error().to_string();
    assert!(ambiguous.starts_with("ambiguous dup: ") && ambiguous.matches('~').count() == 2, "{ambiguous}");
    let [each, map] = ["checks-each page1 fee", "checks-map page1 fee"].map(|question| session.ask(question));
    assert!(each.answer().get("tests").is_none() && each.text.len() < map.text.len(), "a plan alone stays short");
    for part in ["plans", "plan_ids", "linked_counts"] {
        assert_eq!(each.answer()[part], map.answer()[part]);
    }
}

#[test]
fn a_name_that_fits_several_is_planned_for_all_of_them() {
    let place = Place::new("boundary-several", 3);
    let mut session = place.open();
    let ids = session.ask("ids dup").answer().as_str().unwrap().replace('\n', " ");
    assert_eq!(ids.split(' ').count(), 2);
    let tests = |answer: &Value| {
        let mut names: Vec<String> =
            answer["tests"].as_array().unwrap().iter().map(|one| one["name"].to_string()).collect();
        names.sort();
        names
    };
    let [by_name, by_ids] = ["dup", &ids].map(|names| tests(session.ask(&format!("checks-map {names}")).answer()));
    assert_eq!(by_name, by_ids, "none is left out in silence");
}

#[test]
#[ignore = "a measurement"]
fn single_questions_and_checks_map() {
    const ROUNDS: usize = 7;
    let mut all = [How::Single, How::ChecksMap].map(|how| (how, Log::default(), 0, 0));
    for task in TASKS {
        let mut best: [Vec<u128>; 2] = Default::default();
        for round in 0..ROUNDS {
            for turn in 0..2 {
                let at = (round + turn) % 2;
                let (how, sum, done, wrong) = &mut all[at];
                let log = work(&Place::new("boundary-measure", 12), task, *how);
                if round == 0 {
                    sum.calls += log.calls;
                    sum.bytes += log.bytes;
                    *done += usize::from(right(task, &log));
                    *wrong += usize::from(goes_on_after_an_error(&log));
                    best[at] = log.times;
                } else {
                    best[at].iter_mut().zip(log.times).for_each(|(best, now)| *best = now.min(*best));
                }
            }
        }
        all.iter_mut().zip(best).for_each(|((_, sum, ..), best)| sum.times.extend(best));
    }
    for (how, mut log, done, wrong) in all {
        let name = format!("boundary.{how:?}").to_lowercase();
        measured(&format!("{name}.calls"), log.calls, "calls");
        measured(&format!("{name}.bytes"), log.bytes, "bytes");
        measured(&format!("{name}.p95"), percentile(&mut log.times, 95), "us");
        measured(&format!("{name}.after-error"), wrong, "runs");
        println!("answered {name} right = {done} of {}", TASKS.len());
    }
}
